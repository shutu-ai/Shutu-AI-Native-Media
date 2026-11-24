//! 会话状态机（M1-T4）：握手 → 服务循环（读任务/写任务分离）。
//!
//! 时序纪律（P1-2）：
//! - 握手期每一步读/写都有界（总预算 = `handshake_timeout`）；
//! - 服务期：客户端静默超 `idle_timeout` → 断连；每次 `write_all` 有
//!   `record_read_timeout` 上限（慢消费者不会挂死会话任务）；
//! - 违约处理 fail-closed：ERROR（尽力送达）→ 断连，绝无降级继续。

use std::os::windows::io::AsHandle;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::{mpsc, Notify};

use crate::control as ctl;
use crate::ffi;
use crate::server::{FrameQueue, ServerShared};

/// 会话结束原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionOutcome {
    /// 正常（SHUTDOWN 送达、ERROR 送达或对端主动断开）。
    Graceful,
    /// 协议违约/超时（fail-closed 断连；计入 rejected）。
    ProtocolViolation(String),
    /// I/O/OS 层失败（非对端违约）。
    IoError(String),
}

/// 读任务 → 写任务的 ERROR 注入通道容量（写任务阻塞时最多积压 4 条）。
const ERROR_CHANNEL_CAP: usize = 4;

/// 运行一个完整会话（连接已建立）。
pub(crate) async fn run_session(
    server: NamedPipeServer,
    shared: Arc<ServerShared>,
) -> SessionOutcome {
    // 对端 PID（S3 输入）：连接后即可查询；失败按 I/O 层失败断连（fail-closed）
    let pipe_client_pid = match ffi::pipe_peer_pid(server.as_handle(), false) {
        Ok(pid) => pid,
        Err(e) => return SessionOutcome::IoError(format!("peer pid: {e}")),
    };

    let (mut reader, mut writer) = tokio::io::split(server);
    let started = Instant::now();

    // —— 握手（顺序；读写都在本任务，总预算 handshake_timeout）——
    let handshake_deadline = started + shared.config.handshake_timeout;
    if let Err(e) = run_handshake(
        &mut reader,
        &mut writer,
        &shared,
        pipe_client_pid,
        handshake_deadline,
    )
    .await
    {
        return e;
    }

    // 握手成功 → 注册本会话的独立帧队列（M1-T6 KI-G0-2 广播扇出的目标；
    // 先于 announce_initial，保证随后 HEALTH 的 backlog 已含本会话）→ 通告。
    let frame_queue = Arc::new(FrameQueue::new(
        shared.config.frame_queue_frames,
        shared.config.frame_queue_bytes,
    ));
    {
        let mut sessions = shared.sessions.lock().unwrap_or_else(|p| p.into_inner());
        sessions.push(frame_queue.clone());
    }
    if let Err(e) = announce_initial(&mut writer, &shared).await {
        unregister_queue(&shared, &frame_queue);
        return e;
    }

    // —— 服务循环：读任务 / 写任务 ——
    let (error_tx, error_rx) = mpsc::channel(ERROR_CHANNEL_CAP);
    let closed = Arc::new(Notify::new());

    let closed_for_reader = closed.clone();
    let reader_task = tokio::spawn({
        let shared = shared.clone();
        let error_tx = error_tx.clone();
        async move {
            let outcome = read_loop(reader, &shared, error_tx).await;
            closed_for_reader.notify_waiters();
            outcome
        }
    });
    let closed_for_final = closed.clone();
    let writer_queue = frame_queue.clone();
    let writer_task = tokio::spawn({
        let shared = shared.clone();
        async move { write_loop(writer, &shared, error_rx, closed, writer_queue).await }
    });

    let reader_outcome = reader_task
        .await
        .unwrap_or_else(|e| SessionOutcome::IoError(format!("reader task panicked: {e}")));
    // 读任务已结束 → 通知写任务收尾（写任务另有 write 超时兜底）
    closed_for_final.notify_waiters();
    let writer_outcome = writer_task
        .await
        .unwrap_or_else(|e| SessionOutcome::IoError(format!("writer task panicked: {e}")));

    // 注销本会话队列（此后 push_frame 不再向其扇出）。
    unregister_queue(&shared, &frame_queue);

    // 违约优先于优雅（指标按最严格事实记录）
    if matches!(reader_outcome, SessionOutcome::ProtocolViolation(_)) {
        return reader_outcome;
    }
    if matches!(writer_outcome, SessionOutcome::ProtocolViolation(_)) {
        return writer_outcome;
    }
    match writer_outcome {
        SessionOutcome::Graceful => SessionOutcome::Graceful,
        SessionOutcome::IoError(_) => writer_outcome,
        SessionOutcome::ProtocolViolation(_) => unreachable!("上方已处理"),
    }
}

/// 握手期读到的记录（控制 = 拥有的消息值；FRAME = 方向违约标记）。
enum HandshakeMsg {
    Control(ctl::ControlMessage),
    Frame,
}

/// 握手三步：HELLO → HELLO_ACK → HANDSHAKE_CONFIRM。
async fn run_handshake(
    reader: &mut ReadHalf<NamedPipeServer>,
    writer: &mut WriteHalf<NamedPipeServer>,
    shared: &Arc<ServerShared>,
    pipe_client_pid: u32,
    deadline: Instant,
) -> Result<(), SessionOutcome> {
    // 1. HELLO
    let msg = read_record(reader, shared, deadline).await?;
    let hello = match msg {
        HandshakeMsg::Control(ctl::ControlMessage::Hello(h)) => h,
        HandshakeMsg::Control(_) => {
            return Err(violation(
                writer,
                ctl::err_code::NOT_HANDSHAKED,
                "handshake: expected HELLO",
            )
            .await);
        }
        HandshakeMsg::Frame => {
            return Err(violation(
                writer,
                ctl::err_code::BAD_KIND,
                "handshake: frame before handshake",
            )
            .await);
        }
    };
    if hello.client_pid != pipe_client_pid {
        return Err(violation(
            writer,
            ctl::err_code::IDENTITY_MISMATCH,
            "HELLO client_pid != pipe peer pid",
        )
        .await);
    }

    // 2. HELLO_ACK（server_nonce + challenge 随机生成；CSPRNG 失败 = 环境故障 → 断连）
    let mut challenge = [0u8; 32];
    let mut nonce_bytes = [0u8; 8];
    if ffi::random_bytes(&mut challenge).is_err() || ffi::random_bytes(&mut nonce_bytes).is_err() {
        return Err(SessionOutcome::IoError("CSPRNG failed".into()));
    }
    let ack = ctl::HelloAck {
        proto_ver: ctl::PROTOCOL_VERSION,
        server_pid: std::process::id(),
        server_nonce: u64::from_le_bytes(nonce_bytes),
        challenge,
    };
    write_bounded(
        writer,
        &encode_control(&ctl::ControlMessage::HelloAck(ack)),
        deadline,
    )
    .await?;

    // 3. HANDSHAKE_CONFIRM
    let msg = read_record(reader, shared, deadline).await?;
    match msg {
        HandshakeMsg::Control(ctl::ControlMessage::HandshakeConfirm(c))
            if c.client_nonce == hello.client_nonce && c.challenge_echo == challenge =>
        {
            Ok(())
        }
        HandshakeMsg::Control(ctl::ControlMessage::HandshakeConfirm(_)) => Err(violation(
            writer,
            ctl::err_code::CHALLENGE_MISMATCH,
            "HANDSHAKE_CONFIRM nonce/challenge mismatch",
        )
        .await),
        HandshakeMsg::Control(_) => Err(violation(
            writer,
            ctl::err_code::NOT_HANDSHAKED,
            "handshake: expected CONFIRM",
        )
        .await),
        HandshakeMsg::Frame => Err(violation(
            writer,
            ctl::err_code::BAD_KIND,
            "handshake: frame before handshake",
        )
        .await),
    }
}

/// 握手成功后的即时通告：FORMAT_ANNOUNCE（若已设）+ HEALTH(Serving)。
async fn announce_initial(
    writer: &mut WriteHalf<NamedPipeServer>,
    shared: &Arc<ServerShared>,
) -> Result<(), SessionOutcome> {
    let deadline = Instant::now() + shared.config.record_read_timeout;
    let format = *shared.format.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(fa) = format {
        write_bounded(
            writer,
            &encode_control(&ctl::ControlMessage::FormatAnnounce(fa)),
            deadline,
        )
        .await?;
    }
    write_bounded(
        writer,
        &encode_control(&ctl::ControlMessage::Health(health_now(shared))),
        deadline,
    )
    .await
}

/// 当前 HEALTH 快照（backlog = 全部会话队列水位之和）。
fn health_now(shared: &ServerShared) -> ctl::Health {
    let backlog = shared.backlog_frames();
    let snap = shared.metrics.snapshot();
    ctl::Health {
        state: ctl::HealthState::Serving,
        backlog_frames: u32::try_from(backlog).unwrap_or(u32::MAX),
        dropped_total: snap.dropped_total,
        delivered_total: snap.delivered_total,
        uptime_ms: u64::try_from(shared.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// 按指针身份从注册表移除会话队列（幂等；只在会话任务内调用）。
fn unregister_queue(shared: &Arc<ServerShared>, queue: &Arc<FrameQueue>) {
    let mut sessions = shared.sessions.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(pos) = sessions.iter().position(|q| Arc::ptr_eq(q, queue)) {
        sessions.swap_remove(pos);
    }
}

/// 读循环：分帧解码 + 速率限制 + 空闲超时（fail-closed）。
async fn read_loop(
    mut reader: ReadHalf<NamedPipeServer>,
    shared: &Arc<ServerShared>,
    error_tx: mpsc::Sender<ctl::ErrorMsg>,
) -> SessionOutcome {
    let mut last_seen = Instant::now();
    let mut rate = TokenBucket::new(
        shared.config.control_rate_per_sec,
        shared.config.control_burst,
    );
    let mut header = [0u8; ctl::limit::RECORD_HEADER_LEN];
    loop {
        let deadline = last_seen + shared.config.idle_timeout;
        match tokio::time::timeout_at(deadline.into(), reader.read_exact(&mut header)).await {
            Err(_elapsed) => {
                return SessionOutcome::ProtocolViolation("idle timeout".into());
            }
            Ok(Err(e)) => {
                return if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    SessionOutcome::Graceful // 对端主动断开
                } else {
                    SessionOutcome::IoError(format!("read header: {e}"))
                };
            }
            Ok(Ok(_)) => {}
        }
        let header = match ctl::decode_record_header(&header) {
            Ok(h) => h,
            Err(e) => {
                let _ = error_tx
                    .send(ctl::ErrorMsg {
                        code: wire_code(&e),
                        context_seq: 0,
                    })
                    .await;
                return SessionOutcome::ProtocolViolation(decode_err("header", &e));
            }
        };
        let mut body = vec![0u8; header.body_len as usize];
        let body_deadline = Instant::now() + shared.config.record_read_timeout;
        match tokio::time::timeout_at(body_deadline.into(), reader.read_exact(&mut body)).await {
            Err(_elapsed) => {
                return SessionOutcome::ProtocolViolation("record body timeout".into());
            }
            Ok(Err(e)) => return SessionOutcome::IoError(format!("read body: {e}")),
            Ok(Ok(_)) => {}
        }
        let mut full = Vec::with_capacity(ctl::limit::RECORD_HEADER_LEN + body.len());
        full.extend_from_slice(&header.encode());
        full.extend_from_slice(&body);
        let msg = match ctl::decode_record(&full) {
            Ok(m) => m,
            Err(e) => {
                let _ = error_tx
                    .send(ctl::ErrorMsg {
                        code: wire_code(&e),
                        context_seq: 0,
                    })
                    .await;
                return SessionOutcome::ProtocolViolation(decode_err("record", &e));
            }
        };
        // 速率限制（仅控制记录；FRAME 本就违约）
        if !rate.try_take() {
            let _ = error_tx
                .send(ctl::ErrorMsg {
                    code: ctl::err_code::RATE_LIMITED,
                    context_seq: 0,
                })
                .await;
            return SessionOutcome::ProtocolViolation("control rate exceeded".into());
        }
        match msg {
            ctl::WireMessage::Control(ctl::ControlMessage::Heartbeat(_)) => {
                last_seen = Instant::now();
            }
            ctl::WireMessage::Control(_) => {
                // 握手后客户端只允许 HEARTBEAT（HELLO/CONFIRM 重发 = 违约；其余方向不符）
                let _ = error_tx
                    .send(ctl::ErrorMsg {
                        code: ctl::err_code::BAD_KIND,
                        context_seq: 0,
                    })
                    .await;
                return SessionOutcome::ProtocolViolation(
                    "unexpected control kind after handshake".into(),
                );
            }
            ctl::WireMessage::Frame(_) => {
                let _ = error_tx
                    .send(ctl::ErrorMsg {
                        code: ctl::err_code::BAD_KIND,
                        context_seq: 0,
                    })
                    .await;
                return SessionOutcome::ProtocolViolation("frame from client".into());
            }
        }
    }
}

/// 写循环：ERROR（最高优先）→ SHUTDOWN → 格式/健康 → 帧 → 心跳。
/// 帧来源 = 本会话独立队列（`queue`；由 push_frame 广播入队）。
async fn write_loop(
    mut writer: WriteHalf<NamedPipeServer>,
    shared: &Arc<ServerShared>,
    mut error_rx: mpsc::Receiver<ctl::ErrorMsg>,
    closed: Arc<Notify>,
    queue: Arc<FrameQueue>,
) -> SessionOutcome {
    let write_timeout = shared.config.record_read_timeout;
    let mut heartbeat = tokio::time::interval(shared.config.heartbeat_interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut heartbeat_counter: u64 = 0;
    let mut sent_format: Option<ctl::FormatAnnounce> = None;

    loop {
        let write_deadline = Instant::now() + write_timeout;
        tokio::select! {
            biased;

            err = error_rx.recv() => {
                return match err {
                    Some(e) => {
                        if write_bounded(
                            &mut writer,
                            &encode_control(&ctl::ControlMessage::Error(e)),
                            write_deadline,
                        )
                        .await
                        .is_err()
                        {
                            SessionOutcome::IoError("write ERROR failed".into())
                        } else {
                            SessionOutcome::Graceful // ERROR 已送达，正常收尾
                        }
                    }
                    None => SessionOutcome::Graceful, // 读任务端已丢弃
                };
            }
            _ = wait_shutdown(shared) => {
                let reason = shared
                    .shutdown
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .unwrap_or(ctl::ShutdownReason::Normal);
                let shutdown = ctl::Shutdown { reason };
                if write_bounded(
                    &mut writer,
                    &encode_control(&ctl::ControlMessage::Shutdown(shutdown)),
                    write_deadline,
                )
                .await
                .is_err()
                {
                    return SessionOutcome::IoError("write SHUTDOWN failed".into());
                }
                return SessionOutcome::Graceful;
            }
            _ = closed.notified() => {
                return SessionOutcome::Graceful;
            }
            _ = shared.health_requested.notified() => {
                // 格式槽变化 → 通告；然后发送当前 HEALTH
                let current = *shared.format.lock().unwrap_or_else(|p| p.into_inner());
                if current != sent_format {
                    if let Some(fa) = current {
                        if write_bounded(
                            &mut writer,
                            &encode_control(&ctl::ControlMessage::FormatAnnounce(fa)),
                            write_deadline,
                        )
                        .await
                        .is_err()
                        {
                            return SessionOutcome::IoError("write FORMAT_ANNOUNCE failed".into());
                        }
                    }
                    sent_format = current;
                }
                if write_bounded(
                    &mut writer,
                    &encode_control(&ctl::ControlMessage::Health(health_now(shared))),
                    write_deadline,
                )
                .await
                .is_err()
                {
                    return SessionOutcome::IoError("write HEALTH failed".into());
                }
            }
            frame = queue.pop() => {
                // 段3s 服务端写耗时（PERF_PLAN v1.1 §4.4；仅记录）
                let t_write_start = crate::ffi::qpc_now_ns().unwrap_or(0);
                if write_bounded(&mut writer, &frame, write_deadline).await.is_err() {
                    return SessionOutcome::IoError("write frame failed".into());
                }
                let t_write_done = crate::ffi::qpc_now_ns().unwrap_or(0);
                shared
                    .metrics
                    .record_frame_write(t_write_done.saturating_sub(t_write_start));
                shared.metrics.record_delivered(1);
            }
            _ = heartbeat.tick() => {
                heartbeat_counter += 1;
                let hb = ctl::Heartbeat { counter: heartbeat_counter };
                if write_bounded(
                    &mut writer,
                    &encode_control(&ctl::ControlMessage::Heartbeat(hb)),
                    write_deadline,
                )
                .await
                .is_err()
                {
                    return SessionOutcome::IoError("write HEARTBEAT failed".into());
                }
            }
        }
    }
}

// —— 共用小件 ——

/// 令牌桶（客户端控制消息速率限制；契约 §3）。
struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl TokenBucket {
    fn new(rate_per_sec: u32, burst: u32) -> Self {
        Self {
            tokens: f64::from(burst),
            capacity: f64::from(burst),
            refill_per_sec: f64::from(rate_per_sec),
            last: Instant::now(),
        }
    }

    fn try_take(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// `ControlError` → 线上错误码（fail-closed 回执）。
fn wire_code(e: &ctl::ControlError) -> u32 {
    match e {
        ctl::ControlError::BadVersion { .. } => ctl::err_code::BAD_VERSION,
        ctl::ControlError::Truncated { .. } | ctl::ControlError::BadLength { .. } => {
            ctl::err_code::BAD_LENGTH
        }
        ctl::ControlError::BadKind { .. } => ctl::err_code::BAD_KIND,
        ctl::ControlError::ReservedNotZero | ctl::ControlError::FieldInvalid { .. } => {
            ctl::err_code::BAD_LENGTH
        }
        ctl::ControlError::PayloadInvalid => ctl::err_code::PAYLOAD_INVALID,
    }
}

/// 解码错误的稳定描述（fail-closed 记录用）。
fn decode_err(stage: &str, e: &ctl::ControlError) -> String {
    format!("{stage}: {} ({e:?})", e.kind())
}

/// 违约收尾：尽力发送 ERROR 后断连。
async fn violation(
    writer: &mut WriteHalf<NamedPipeServer>,
    code: u32,
    detail: &str,
) -> SessionOutcome {
    let msg = ctl::ErrorMsg {
        code,
        context_seq: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let _ = write_bounded(
        writer,
        &encode_control(&ctl::ControlMessage::Error(msg)),
        deadline,
    )
    .await;
    SessionOutcome::ProtocolViolation(detail.to_string())
}

/// 有界写（超时/失败即会话终结——绝不无限等待）。
async fn write_bounded(
    writer: &mut WriteHalf<NamedPipeServer>,
    bytes: &[u8],
    deadline: Instant,
) -> Result<(), SessionOutcome> {
    match tokio::time::timeout_at(deadline.into(), writer.write_all(bytes)).await {
        Err(_elapsed) => Err(SessionOutcome::ProtocolViolation("write timeout".into())),
        Ok(Err(e)) => Err(SessionOutcome::IoError(format!("write: {e}"))),
        Ok(Ok(())) => Ok(()),
    }
}

/// 握手期单条记录读取（头 + 体 → 解码）。
async fn read_record(
    reader: &mut ReadHalf<NamedPipeServer>,
    shared: &Arc<ServerShared>,
    deadline: Instant,
) -> Result<HandshakeMsg, SessionOutcome> {
    let mut header = [0u8; ctl::limit::RECORD_HEADER_LEN];
    match tokio::time::timeout_at(deadline.into(), reader.read_exact(&mut header)).await {
        Err(_elapsed) => Err(SessionOutcome::ProtocolViolation(
            "handshake timeout".into(),
        )),
        Ok(Err(e)) => Err(SessionOutcome::IoError(format!("handshake read: {e}"))),
        Ok(Ok(_)) => Ok(()),
    }?;
    let header = ctl::decode_record_header(&header)
        .map_err(|e| SessionOutcome::ProtocolViolation(decode_err("handshake header", &e)))?;
    let mut body = vec![0u8; header.body_len as usize];
    let body_deadline = Instant::now() + shared.config.record_read_timeout;
    match tokio::time::timeout_at(body_deadline.into(), reader.read_exact(&mut body)).await {
        Err(_elapsed) => Err(SessionOutcome::ProtocolViolation(
            "handshake body timeout".into(),
        )),
        Ok(Err(e)) => Err(SessionOutcome::IoError(format!("handshake body: {e}"))),
        Ok(Ok(_)) => Ok(()),
    }?;
    let mut full = Vec::with_capacity(ctl::limit::RECORD_HEADER_LEN + body.len());
    full.extend_from_slice(&header.encode());
    full.extend_from_slice(&body);
    match ctl::decode_record(&full)
        .map_err(|e| SessionOutcome::ProtocolViolation(decode_err("handshake record", &e)))?
    {
        ctl::WireMessage::Control(c) => Ok(HandshakeMsg::Control(c)),
        ctl::WireMessage::Frame(_) => Ok(HandshakeMsg::Frame),
    }
}

/// 等待 shutdown 置位（notified 注册先于槽检查——避免唤醒丢失）。
async fn wait_shutdown(shared: &ServerShared) {
    let notified = shared.shutdown_notify.notified();
    if shared.is_shutdown() {
        return;
    }
    notified.await;
}

/// 控制消息编码（内部消息均构造合法；失败不可达）。
fn encode_control(msg: &ctl::ControlMessage) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    ctl::encode_control(msg, &mut out)
        .unwrap_or_else(|e| unreachable!("内部控制消息编码失败: {e:?}"));
    out
}
