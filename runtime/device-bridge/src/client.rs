//! Named Pipe 客户端（M1-T4/T5）：连接 → 服务端身份核验 → 握手 → 接收循环。
//!
//! 职责（任务文档 §3 + §4-6）：
//! 1. **服务端身份核验（S3，先于任何应用层消息）**：`GetNamedPipeServerProcessId`
//!    取服务端 PID → `QueryFullProcessImageNameW` 比对映像名 → HELLO_ACK 的
//!    `server_pid` 必须与管道对端一致。核验失败即断开（fail-closed）。
//! 2. 握手（HELLO → HELLO_ACK → HANDSHAKE_CONFIRM），每步有界（P1-2）。
//! 3. 接收循环：完整 payload 校验由 `ctl::decode_record` 强制（长度绑定
//!    `body_len - 96 == payload_len`，禁止只验 96B 头）；客户端侧代际/序号
//!    重放锚（跨重连保留）；HEARTBEAT 保活；SHUTDOWN 优雅退出。
//! 4. 重连：保留重放锚，接受**发送方代际前进**（`gen > last`）后 seq 重新计数；
//!    同代 seq 回退 / 代际回退 = 重放（计入 invalid，不投递）。

use std::os::windows::io::AsHandle;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

use crate::control as ctl;
use crate::ffi;
use crate::stages::{SharedStageSamples, StageSamples};

/// 客户端配置（全字段 fail-closed 校验见 [`ClientConfig::validate`]）。
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// 管道名（`\\.\pipe\<name>`）。
    pub pipe_name: String,
    /// 期望的服务端映像文件名（如 `pipe-server.exe`，大小写不敏感）。
    /// `None` = 跳过映像核验（仅限进程内测试；跨进程必须提供）。
    pub server_image_hint: Option<String>,
    /// 握手每步读超时（总预算 = 2× 此值 + 写超时）。
    pub handshake_timeout: Duration,
    /// 客户端 HEARTBEAT 周期（必须 < 服务端 idle_timeout）。
    pub heartbeat_interval: Duration,
    /// 单条记录读超时（含首字节等待上限）。
    pub record_read_timeout: Duration,
    /// 连接重试次数（服务端尚未监听时的 NotFound 重试）。
    pub connect_retries: u32,
    /// 连接重试间隔。
    pub connect_retry_interval: Duration,
}

impl ClientConfig {
    /// 生产缺省：5s 握手步长、2s 心跳、10s 记录超时、40×25ms 连接重试（=1s 窗口）。
    pub fn with_defaults(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            server_image_hint: None,
            handshake_timeout: Duration::from_secs(5),
            heartbeat_interval: Duration::from_secs(2),
            record_read_timeout: Duration::from_secs(10),
            connect_retries: 40,
            connect_retry_interval: Duration::from_millis(25),
        }
    }

    /// 校验（fail-closed：非法配置拒绝启动）。
    ///
    /// # Errors
    /// 任一字段越界（空管道名 / 零超时 / 心跳 ≥ 握手步长等）。
    pub fn validate(&self) -> Result<(), String> {
        let or = |cond: bool, msg: &str| if cond { Ok(()) } else { Err(msg.to_string()) };
        or(!self.pipe_name.is_empty(), "pipe_name 不能为空")
            .and_then(|_| {
                or(
                    self.handshake_timeout >= Duration::from_millis(100),
                    "handshake_timeout 过小",
                )
            })
            .and_then(|_| {
                or(
                    !self.heartbeat_interval.is_zero(),
                    "heartbeat_interval 必须为正",
                )
            })
            .and_then(|_| {
                or(
                    self.heartbeat_interval < self.handshake_timeout,
                    "heartbeat_interval 必须小于 handshake_timeout",
                )
            })
            .and_then(|_| {
                or(
                    !self.record_read_timeout.is_zero(),
                    "record_read_timeout 必须为正",
                )
            })
            .and_then(|_| or(self.connect_retries > 0, "connect_retries 必须为正"))
    }
}

/// 客户端累计统计（跨重连累计；重放锚也跨重连保留）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientStats {
    /// 已投递（通过校验 + 回调）的帧数。
    pub delivered_total: u64,
    /// 被重放锚拒绝的帧数（同代 seq 回退 / 代际回退）。
    pub invalid_total: u64,
    /// payload 图案校验失败数（仅当接收方校验图案时使用；库层恒 0）。
    pub corrupt_total: u64,
    /// 收到的总字节数（含 8B 头 + envelope + payload）。
    pub bytes_total: u64,
    /// 重连次数。
    pub reconnects: u32,
    /// 锚点（最后接受的 generation, seq）。
    pub last_generation: u64,
    pub last_seq: u64,
}

/// `run` 的结束原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientEnd {
    /// 收到服务端 SHUTDOWN。
    Shutdown,
    /// 到达调用方给定 deadline。
    Deadline,
    /// 连接断开（EOF / I/O 错误 / 读超时）。
    Disconnected(String),
    /// 服务端协议违约（坏记录 / 非法控制序列）。
    ServerViolation(String),
    /// 服务端通过 ERROR 报告本会话错误（code = 线上错误码）。
    ServerError(u32),
}

/// 客户端代际/序号重放锚（M1-T4 §2-3：重连后 `gen > last` 重置 seq 基线；
/// 同代必须严格递增；回退一律拒绝）。
#[derive(Debug, Default)]
struct FrameAnchor {
    last: Option<(u64, u64)>,
}

impl FrameAnchor {
    /// 校验并推进。返回 false = 重放/回退（不推进锚）。
    fn check(&mut self, generation: u64, seq: u64) -> bool {
        let ok = match self.last {
            None => true,
            Some((lg, ls)) => generation > lg || (generation == lg && seq > ls),
        };
        if ok {
            self.last = Some((generation, seq));
        }
        ok
    }
}

/// Named Pipe 客户端。
pub struct PipeClient {
    cfg: ClientConfig,
    conn: Option<NamedPipeClient>,
    stats: ClientStats,
    anchor: FrameAnchor,
    /// 最近一次 FORMAT_ANNOUNCE（跨重连保留；供观测层读取）。
    last_format: Option<ctl::FormatAnnounce>,
    /// 分段计时样本（PERF_PLAN v1.1 §4.4；共享句柄——abort 收回路径样本不丢失）。
    stage: SharedStageSamples,
}

impl PipeClient {
    /// 构造（校验配置；不连接）。
    ///
    /// # Errors
    /// [`ClientConfig::validate`] 失败。
    pub fn new(cfg: ClientConfig) -> Result<Self, String> {
        cfg.validate()?;
        Ok(Self {
            cfg,
            conn: None,
            stats: ClientStats::default(),
            anchor: FrameAnchor::default(),
            last_format: None,
            stage: StageSamples::shared(),
        })
    }

    /// 当前统计快照。
    pub fn stats(&self) -> ClientStats {
        self.stats
    }

    /// 分段计时样本句柄（段3c/4/6；run 结束后仍可读——abort 路径安全）。
    pub fn stage_handle(&self) -> SharedStageSamples {
        std::sync::Arc::clone(&self.stage)
    }

    /// 最近一次 FORMAT_ANNOUNCE（尚未收到时为 None）。
    pub fn last_format(&self) -> Option<ctl::FormatAnnounce> {
        self.last_format
    }

    /// 连接 + 身份核验 + 握手（幂等：已有连接则先丢弃重连）。
    ///
    /// # Errors
    /// 连接重试耗尽 / 身份核验失败 / 握手违约（全部 fail-closed）。
    pub async fn connect(&mut self) -> Result<(), String> {
        self.conn = None;
        let mut pipe = self.open_with_retry().await?;
        let pipe_pid = ffi::pipe_peer_pid(pipe.as_handle(), true)
            .map_err(|e| format!("server pid query: {e}"))?;

        // S3-1：映像名核验（先于任何应用层消息——OS 事实优先）
        if let Some(hint) = &self.cfg.server_image_hint {
            let image = ffi::process_image_path(pipe_pid)
                .map_err(|e| format!("server image query: {e}"))?;
            let actual = std::path::Path::new(&image)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if !actual.eq_ignore_ascii_case(hint) {
                return Err(format!(
                    "server image mismatch: expected {hint}, got {actual} ({image})"
                ));
            }
        }

        self.handshake(&mut pipe, pipe_pid).await?;
        self.conn = Some(pipe);
        Ok(())
    }

    /// 断开当前连接并重新 connect（重放锚与统计保留）。
    ///
    /// # Errors
    /// 同 [`PipeClient::connect`]。
    pub async fn reconnect(&mut self) -> Result<(), String> {
        self.conn = None;
        self.stats.reconnects += 1;
        self.connect().await
    }

    /// 接收循环直到 [`ClientEnd`]。每接受一帧回调 `(envelope, payload, 到达 QPC ns)`。
    ///
    /// 接受语义（重放锚）：`gen > last`（代际前进，seq 基线重置）或同代
    /// `seq > last`；回退/重放计入 `invalid_total` 不投递、**不断连**（数据面
    /// 容错）；协议面（坏记录/方向不符）一律 fail-closed 结束会话。
    ///
    /// # Errors
    /// 内部 I/O 系统故障（写心跳失败等）；协议层结果经 [`ClientEnd`] 返回。
    pub async fn run<F>(
        &mut self,
        deadline: Option<Instant>,
        on_frame: &mut F,
    ) -> Result<ClientEnd, String>
    where
        F: FnMut(&media_core::prelude::FrameEnvelope, &[u8], u64),
    {
        let pipe = self
            .conn
            .take()
            .ok_or_else(|| "run: not connected".to_string())?;
        let (mut reader, mut writer) = tokio::io::split(pipe);
        let mut heartbeat = tokio::time::interval(self.cfg.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut hb_counter: u64 = 0;
        let mut header = [0u8; ctl::limit::RECORD_HEADER_LEN];
        // 分段计时句柄克隆（PERF_PLAN v1.1 §4.4；锁内无 await）
        let stage = std::sync::Arc::clone(&self.stage);

        let deadline_fut = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(deadline_fut);

        loop {
            let read_deadline = Instant::now() + self.cfg.record_read_timeout;
            tokio::select! {
                r = tokio::time::timeout_at(read_deadline.into(), reader.read_exact(&mut header)) => {
                    match r {
                        Err(_elapsed) => break Ok(ClientEnd::Disconnected("record header timeout".into())),
                        Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                            break Ok(ClientEnd::Disconnected("server closed connection".into()));
                        }
                        Ok(Err(e)) => break Ok(ClientEnd::Disconnected(format!("read header: {e}"))),
                        Ok(Ok(_)) => {}
                    }
                    let hdr = match ctl::decode_record_header(&header) {
                        Ok(h) => h,
                        Err(e) => break Ok(ClientEnd::ServerViolation(format!("header: {e:?}"))),
                    };
                    // body_len 已由头解码限长（≤ 上限才放行）——分配有据（fail-closed）
                    let mut body = vec![0u8; hdr.body_len as usize];
                    let body_deadline = Instant::now() + self.cfg.record_read_timeout;
                    // 段3c 起点（体 read_exact 前——头读取等待含生产者节拍间隙，
                    // 属调度而非传输，不计入；PERF_PLAN v1.1.1 §4.4 修正）
                    let t_read_start = ffi::qpc_now_ns().unwrap_or(0);
                    match tokio::time::timeout_at(body_deadline.into(), reader.read_exact(&mut body)).await {
                        Err(_elapsed) => break Ok(ClientEnd::Disconnected("record body timeout".into())),
                        Ok(Err(e)) => break Ok(ClientEnd::Disconnected(format!("read body: {e}"))),
                        Ok(Ok(_)) => {}
                    }
                    // 段3c 终点（体读取完成；仅帧记录落样本）
                    let t_read_done = ffi::qpc_now_ns().unwrap_or(0);
                    let mut full = Vec::with_capacity(ctl::limit::RECORD_HEADER_LEN + body.len());
                    full.extend_from_slice(&hdr.encode());
                    full.extend_from_slice(&body);
                    let msg = match ctl::decode_record(&full) {
                        Ok(m) => m,
                        Err(e) => break Ok(ClientEnd::ServerViolation(format!("record: {e:?}"))),
                    };
                    match msg {
                        ctl::WireMessage::Frame(fr) => {
                            self.stats.bytes_total +=
                                (ctl::limit::RECORD_HEADER_LEN + body.len()) as u64;
                            if self.anchor.check(fr.envelope.generation, fr.envelope.seq) {
                                self.stats.delivered_total += 1;
                                self.stats.last_generation = fr.envelope.generation;
                                self.stats.last_seq = fr.envelope.seq;
                                // 段4 终点（分配+拼接+解码+重放锚推进；仅投递帧落样本，
                                // 与端到端时延总体一致——重放帧不记录）
                                let t_decode_done = ffi::qpc_now_ns().unwrap_or(0);
                                StageSamples::with_lock(&stage, |s| {
                                    s.record_read_io(t_read_done.saturating_sub(t_read_start));
                                    s.record_decode(t_decode_done.saturating_sub(t_read_done));
                                });
                                let arrival_ns = ffi::qpc_now_ns().unwrap_or(0);
                                on_frame(&fr.envelope, fr.payload, arrival_ns);
                                // 段6：到达点 → on_frame 返回（含段5 校验；差值≈净投递成本）
                                let t_cb_done = ffi::qpc_now_ns().unwrap_or(0);
                                StageSamples::with_lock(&stage, |s| {
                                    s.record_callback(t_cb_done.saturating_sub(arrival_ns));
                                });
                            } else {
                                self.stats.invalid_total += 1;
                            }
                        }
                        ctl::WireMessage::Control(ctl::ControlMessage::Heartbeat(_)) => {}
                        ctl::WireMessage::Control(ctl::ControlMessage::FormatAnnounce(fa)) => {
                            self.last_format = Some(fa);
                        }
                        ctl::WireMessage::Control(ctl::ControlMessage::Health(_)) => {}
                        ctl::WireMessage::Control(ctl::ControlMessage::Shutdown(_)) => {
                            break Ok(ClientEnd::Shutdown);
                        }
                        ctl::WireMessage::Control(ctl::ControlMessage::Error(e)) => {
                            break Ok(ClientEnd::ServerError(e.code));
                        }
                        ctl::WireMessage::Control(other) => {
                            // HELLO/HELLO_ACK/CONFIRM 自服务端→客户端 = 方向违约
                            break Ok(ClientEnd::ServerViolation(format!(
                                "unexpected control from server: {other:?}"
                            )));
                        }
                    }
                }
                _ = heartbeat.tick() => {
                    hb_counter += 1;
                    let hb = ctl::Heartbeat { counter: hb_counter };
                    let write_deadline = Instant::now() + self.cfg.record_read_timeout;
                    if write_bounded(
                        &mut writer,
                        &encode_control(&ctl::ControlMessage::Heartbeat(hb)),
                        write_deadline,
                    )
                    .await
                    .is_err()
                    {
                        break Ok(ClientEnd::Disconnected("heartbeat write failed".into()));
                    }
                }
                _ = deadline_fut.as_mut() => {
                    break Ok(ClientEnd::Deadline);
                }
            }
        }
    }

    // —— 内部 ——

    /// 打开管道（NotFound = 服务端未监听 / ERROR_PIPE_BUSY = 实例占用：
    /// 均按重试窗口处理；其余错误立即失败）。
    async fn open_with_retry(&self) -> Result<NamedPipeClient, String> {
        for _ in 0..self.cfg.connect_retries {
            match ClientOptions::new().open(&self.cfg.pipe_name) {
                Ok(p) => return Ok(p),
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(ERROR_PIPE_BUSY) =>
                {
                    tokio::time::sleep(self.cfg.connect_retry_interval).await;
                }
                Err(e) => return Err(format!("pipe open: {e}")),
            }
        }
        Err("connect retries exhausted: server not listening".into())
    }

    /// 握手三步（每步有界；HELLO_ACK 的 server_pid 必须与管道对端一致）。
    async fn handshake(
        &mut self,
        pipe: &mut NamedPipeClient,
        pipe_server_pid: u32,
    ) -> Result<(), String> {
        let deadline = Instant::now() + self.cfg.handshake_timeout;
        // 1. HELLO（client_nonce 用 CSPRNG）
        let mut nonce_bytes = [0u8; 8];
        ffi::random_bytes(&mut nonce_bytes).map_err(|e| format!("CSPRNG: {e}"))?;
        let client_nonce = u64::from_le_bytes(nonce_bytes);
        let hello = ctl::Hello {
            proto_ver: ctl::PROTOCOL_VERSION,
            client_pid: std::process::id(),
            session_id: 1,
            client_nonce,
            track_id: 1,
        };
        write_bounded(
            pipe,
            &encode_control(&ctl::ControlMessage::Hello(hello)),
            deadline,
        )
        .await?;
        // 2. HELLO_ACK
        let ack = match read_record(pipe, self.cfg.record_read_timeout, deadline).await? {
            ctl::ControlMessage::HelloAck(a) => a,
            other => return Err(format!("handshake: expected HELLO_ACK, got {other:?}")),
        };
        if ack.server_pid != pipe_server_pid {
            return Err(format!(
                "server pid mismatch: pipe peer {pipe_server_pid} vs HELLO_ACK {}",
                ack.server_pid
            ));
        }
        // 3. HANDSHAKE_CONFIRM（nonce + challenge 回显）
        let confirm = ctl::HandshakeConfirm {
            client_nonce,
            challenge_echo: ack.challenge,
        };
        write_bounded(
            pipe,
            &encode_control(&ctl::ControlMessage::HandshakeConfirm(confirm)),
            deadline,
        )
        .await
    }
}

/// `ERROR_PIPE_BUSY`（231）：所有管道实例均忙（单会话被占）。
const ERROR_PIPE_BUSY: i32 = 231;

/// 归一化管道全名：补 `\\.\pipe\` 前缀；并修复 shell 层反斜杠折叠
/// （Git Bash/MSYS 把 `\\.\pipe\x` 折叠为 `\.\pipe\x`——2026-11-14 复评实测）。
///
/// 合法输入三型：裸名（`shutu-x`）→ 全名；全名原样；折叠名修复为全名。
#[must_use]
pub fn full_pipe_name(name: impl Into<String>) -> String {
    let n = name.into();
    if let Some(rest) = n.strip_prefix("\\.\\pipe\\") {
        return format!("\\\\.\\pipe\\{rest}");
    }
    if n.starts_with("\\\\.\\pipe\\") {
        return n;
    }
    format!("\\\\.\\pipe\\{n}")
}

// —— 与 session.rs 同构的有界 I/O 小件（客户端独立持有，避免跨模块耦合） ——

/// 有界写（超时/失败即 Err——绝不无限等待）。
async fn write_bounded<W>(writer: &mut W, bytes: &[u8], deadline: Instant) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin + Send,
{
    match tokio::time::timeout_at(deadline.into(), writer.write_all(bytes)).await {
        Err(_elapsed) => Err("write timeout".into()),
        Ok(Err(e)) => Err(format!("write: {e}")),
        Ok(Ok(())) => Ok(()),
    }
}

/// 握手期单条记录读取（头 + 体 → 解码；帧方向直接报错——握手期不允许帧）。
async fn read_record(
    reader: &mut NamedPipeClient,
    per_step: Duration,
    deadline: Instant,
) -> Result<ctl::ControlMessage, String> {
    let mut header = [0u8; ctl::limit::RECORD_HEADER_LEN];
    match tokio::time::timeout_at(deadline.into(), reader.read_exact(&mut header)).await {
        Err(_elapsed) => Err("handshake timeout".into()),
        Ok(Err(e)) => Err(format!("handshake read: {e}")),
        Ok(Ok(_)) => Ok(()),
    }?;
    let header =
        ctl::decode_record_header(&header).map_err(|e| format!("handshake header: {e:?}"))?;
    let mut body = vec![0u8; header.body_len as usize];
    let body_deadline = Instant::now() + per_step;
    match tokio::time::timeout_at(body_deadline.into(), reader.read_exact(&mut body)).await {
        Err(_elapsed) => Err("handshake body timeout".into()),
        Ok(Err(e)) => Err(format!("handshake body: {e}")),
        Ok(Ok(_)) => Ok(()),
    }?;
    let mut full = Vec::with_capacity(ctl::limit::RECORD_HEADER_LEN + body.len());
    full.extend_from_slice(&header.encode());
    full.extend_from_slice(&body);
    match ctl::decode_record(&full).map_err(|e| format!("handshake record: {e:?}"))? {
        ctl::WireMessage::Control(c) => Ok(c),
        ctl::WireMessage::Frame(_) => Err("handshake: unexpected frame".into()),
    }
}

/// 控制消息编码（内部消息均构造合法；失败不可达）。
fn encode_control(msg: &ctl::ControlMessage) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    ctl::encode_control(msg, &mut out)
        .unwrap_or_else(|e| unreachable!("内部控制消息编码失败: {e:?}"));
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::Instant as TokioInstant;

    use super::{full_pipe_name, ClientConfig, ClientEnd, FrameAnchor, PipeClient};
    use crate::control as ctl;
    use crate::server::{spawn_server, ServerConfig};
    use media_core::prelude::{EnvelopePixelFormat, FrameEnvelope, PlaneLayout};

    /// 管道名归一化：裸名补前缀、全名原样、MSYS 折叠名修复。
    #[test]
    fn full_pipe_name_normalizes_three_input_forms() {
        assert_eq!(full_pipe_name("shutu-x"), "\\\\.\\pipe\\shutu-x");
        assert_eq!(
            full_pipe_name("\\\\.\\pipe\\shutu-x"),
            "\\\\.\\pipe\\shutu-x"
        );
        assert_eq!(full_pipe_name("\\.\\pipe\\shutu-x"), "\\\\.\\pipe\\shutu-x");
    }

    /// 缩短时限的服务端配置（与会话测试一致的 fail-closed 行为）。
    fn short_server_cfg(name: &str, idle: Duration) -> ServerConfig {
        ServerConfig {
            idle_timeout: idle,
            ..ServerConfig::with_defaults(name)
        }
    }

    /// 测试客户端配置（映像核验默认关；进程内测试无法预知 bin 名）。
    fn client_cfg(name: &str, image: Option<&str>) -> ClientConfig {
        ClientConfig {
            server_image_hint: image.map(str::to_string),
            handshake_timeout: Duration::from_secs(2),
            heartbeat_interval: Duration::from_millis(100),
            record_read_timeout: Duration::from_secs(2),
            connect_retries: 100,
            connect_retry_interval: Duration::from_millis(10),
            ..ClientConfig::with_defaults(name)
        }
    }

    fn env_of(seq: u64, gen: u64, payload_len: u32) -> FrameEnvelope {
        FrameEnvelope {
            seq,
            generation: gen,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: EnvelopePixelFormat::Bgra,
            width: 4,
            height: 4,
            planes: [
                PlaneLayout {
                    stride: 16,
                    offset: 0,
                },
                PlaneLayout::ZERO,
                PlaneLayout::ZERO,
                PlaneLayout::ZERO,
            ],
            payload_len,
        }
    }

    fn test_name(suffix: &str) -> String {
        format!(r"\\.\pipe\shutu-t5-{suffix}-{}", std::process::id())
    }

    async fn delivered_within(client: &mut PipeClient, secs: u64) -> Result<ClientEnd, String> {
        let deadline = TokioInstant::now() + Duration::from_secs(secs);
        let mut noop = |_e: &FrameEnvelope, _p: &[u8], _q: u64| {};
        client.run(Some(deadline.into_std()), &mut noop).await
    }

    /// 等待服务端把本会话的帧队列注册进扇出表（M1-T6 多会话语义：
    /// 注册前的 push 一律按实时丢弃，不再有共享队列兜底缓冲）。
    /// 客户端 connect() 在发出 CONFIRM 后即返回，而服务端要读到 CONFIRM
    /// 才注册——测试必须在压帧前对齐这个缝隙。
    async fn wait_session_registered(handle: &crate::server::PipeServerHandle, want: usize) {
        let deadline = TokioInstant::now() + Duration::from_secs(2);
        while handle.registered_sessions() < want {
            assert!(
                TokioInstant::now() < deadline,
                "会话未在 2s 内注册（registered={} want={want}）",
                handle.registered_sessions()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// 握手 + 帧接收（全载荷）+ 统计。
    #[tokio::test]
    async fn client_receives_frames_with_full_payload() {
        let name = test_name("frames");
        let (handle, join) = spawn_server(short_server_cfg(&name, Duration::from_secs(30)))
            .unwrap_or_else(|e| panic!("spawn: {e}"));
        let mut client =
            PipeClient::new(client_cfg(&name, None)).unwrap_or_else(|e| panic!("new: {e}"));
        client
            .connect()
            .await
            .unwrap_or_else(|e| panic!("connect: {e}"));

        wait_session_registered(&handle, 1).await;
        let payload = [0xA5u8; 64];
        for seq in 1..=3u64 {
            handle
                .push_frame(&env_of(seq, 1, 64), &payload)
                .unwrap_or_else(|e| panic!("push {seq}: {e:?}"));
        }

        let mut received: Vec<(u64, usize)> = Vec::new();
        let mut count_frame = |_e: &FrameEnvelope, p: &[u8], _q: u64| {
            received.push((_e.seq, p.len()));
        };
        let deadline = TokioInstant::now() + Duration::from_secs(2);
        let end = tokio::time::timeout(
            Duration::from_secs(5),
            client.run(Some(deadline.into_std()), &mut count_frame),
        )
        .await
        .unwrap_or_else(|_| panic!("run did not end"));
        let end = end.unwrap_or_else(|e| panic!("run err: {e}"));
        assert_eq!(end, ClientEnd::Deadline, "到达 deadline 正常退出");
        let s = client.stats();
        assert_eq!(s.delivered_total, 3, "三帧全投递");
        assert_eq!(s.invalid_total, 0);
        assert_eq!(s.last_seq, 3);
        assert_eq!(s.last_generation, 1);
        assert_eq!(
            s.bytes_total,
            3 * (ctl::limit::RECORD_HEADER_LEN + 96 + 64) as u64
        );
        assert_eq!(
            received,
            vec![(1, 64), (2, 64), (3, 64)],
            "顺序 + 全载荷长度"
        );
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        let _ = join.await;
    }

    /// S3：映像名不符 → 连接被拒（先于握手）。
    #[tokio::test]
    async fn client_rejects_wrong_server_image() {
        let name = test_name("image");
        let (handle, join) = spawn_server(short_server_cfg(&name, Duration::from_secs(30)))
            .unwrap_or_else(|e| panic!("spawn: {e}"));
        let mut client = PipeClient::new(client_cfg(&name, Some("definitely-not-me.exe")))
            .unwrap_or_else(|e| panic!("new: {e}"));
        let err = match client.connect().await {
            Err(e) => e,
            Ok(_) => panic!("映像不符必须拒绝"),
        };
        assert!(err.contains("image mismatch"), "错误须指明映像不符: {err}");
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        let _ = join.await;
    }

    /// 客户端心跳保活：服务端 idle 300ms，客户端心跳 100ms，1s 后仍在服务。
    #[tokio::test]
    async fn client_heartbeat_survives_idle() {
        let name = test_name("hb");
        let (handle, join) = spawn_server(short_server_cfg(&name, Duration::from_millis(300)))
            .unwrap_or_else(|e| panic!("spawn: {e}"));
        let mut client =
            PipeClient::new(client_cfg(&name, None)).unwrap_or_else(|e| panic!("new: {e}"));
        client
            .connect()
            .await
            .unwrap_or_else(|e| panic!("connect: {e}"));
        let end = delivered_within(&mut client, 1)
            .await
            .unwrap_or_else(|e| panic!("run: {e}"));
        assert_eq!(
            end,
            ClientEnd::Deadline,
            "心跳保活 1s 后仍在服务（未被判 idle 断开）"
        );
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        let _ = join.await;
    }

    /// 重连 + 代际语义：同代 seq 回退 = 重放（invalid）；代际前进 = 接受并重置 seq。
    #[tokio::test]
    async fn client_reconnect_and_generation_semantics() {
        let name = test_name("reconnect");
        // 服务端 #1：gen1 seq 1..=3
        let (h1, j1) = spawn_server(short_server_cfg(&name, Duration::from_secs(30)))
            .unwrap_or_else(|e| panic!("spawn1: {e}"));
        let mut client =
            PipeClient::new(client_cfg(&name, None)).unwrap_or_else(|e| panic!("new: {e}"));
        client
            .connect()
            .await
            .unwrap_or_else(|e| panic!("connect1: {e}"));
        wait_session_registered(&h1, 1).await;
        let payload = [1u8; 64];
        for seq in 1..=3u64 {
            h1.push_frame(&env_of(seq, 1, 64), &payload)
                .unwrap_or_else(|e| panic!("push1 {seq}: {e:?}"));
        }
        let end = delivered_within(&mut client, 1)
            .await
            .unwrap_or_else(|e| panic!("run1: {e}"));
        assert_eq!(end, ClientEnd::Deadline);
        assert_eq!(client.stats().delivered_total, 3);
        // 服务端 #1 优雅关停并释放管道名
        h1.shutdown(ctl::ShutdownReason::Normal).await;
        j1.await
            .unwrap_or_else(|e| panic!("join1: {e}"))
            .unwrap_or_else(|e| panic!("accept1: {e}"));
        // j1 只等 accept 循环；**会话任务**仍持有已连接实例（名字仍被占用），
        // server2 的 FIRST-instance create 会失败——等会话真正结束后再重启。
        for _ in 0..100 {
            if h1.metrics().active_sessions == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            h1.metrics().active_sessions,
            0,
            "server2 spawn 前会话必须已结束（名字已释放）"
        );

        // 服务端 #2（新进程级状态=新队列；进程内同名即可复现「服务端重启」）
        let (h2, j2) = spawn_server(short_server_cfg(&name, Duration::from_secs(30)))
            .unwrap_or_else(|e| panic!("spawn2: {e}"));
        client
            .reconnect()
            .await
            .unwrap_or_else(|e| panic!("reconnect: {e}"));
        assert_eq!(client.stats().reconnects, 1);
        wait_session_registered(&h2, 1).await;
        // 同代 seq 回退（服务端 #2 忘记代际推进，重发 gen1 seq2）→ 重放拒绝
        h2.push_frame(&env_of(2, 1, 64), &payload)
            .unwrap_or_else(|e| panic!("push stale: {e:?}"));
        // 代际前进（gen2 seq1）→ 接受，seq 基线重置
        h2.push_frame(&env_of(1, 2, 64), &payload)
            .unwrap_or_else(|e| panic!("push gen2: {e:?}"));
        let end = delivered_within(&mut client, 1)
            .await
            .unwrap_or_else(|e| panic!("run2: {e}"));
        assert_eq!(end, ClientEnd::Deadline);
        let s = client.stats();
        assert_eq!(s.delivered_total, 4, "仅 gen2 seq1 投递");
        assert_eq!(s.invalid_total, 1, "gen1 seq2 回退被拒");
        assert_eq!((s.last_generation, s.last_seq), (2, 1));
        h2.shutdown(ctl::ShutdownReason::Normal).await;
        let _ = j2.await;
    }

    /// 服务端 SHUTDOWN → ClientEnd::Shutdown。
    #[tokio::test]
    async fn client_ends_gracefully_on_shutdown() {
        let name = test_name("shutdown");
        let (handle, join) = spawn_server(short_server_cfg(&name, Duration::from_secs(30)))
            .unwrap_or_else(|e| panic!("spawn: {e}"));
        let mut client =
            PipeClient::new(client_cfg(&name, None)).unwrap_or_else(|e| panic!("new: {e}"));
        client
            .connect()
            .await
            .unwrap_or_else(|e| panic!("connect: {e}"));
        // 延迟关停（让 run 先进入等待）
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            handle.shutdown(ctl::ShutdownReason::Normal).await;
        });
        let end = tokio::time::timeout(Duration::from_secs(3), async {
            let mut noop = |_e: &FrameEnvelope, _p: &[u8], _q: u64| {};
            client.run(None, &mut noop).await
        })
        .await
        .unwrap_or_else(|_| panic!("run did not end after SHUTDOWN"));
        let end = end.unwrap_or_else(|e| panic!("run err: {e}"));
        assert_eq!(end, ClientEnd::Shutdown);
        let _ = join.await;
    }

    /// 重放锚纯单元（表驱动：首帧 / 同代递增 / 同代回退 / 代际前进 / 代际回退）。
    #[test]
    fn frame_anchor_semantics() {
        let mut a = FrameAnchor::default();
        assert!(a.check(1, 1), "首帧接受");
        assert!(a.check(1, 2), "同代递增");
        assert!(!a.check(1, 2), "同代重放拒绝");
        assert!(!a.check(1, 1), "同代回退拒绝");
        assert!(!a.check(0, 9), "代际回退拒绝");
        assert!(a.check(2, 1), "代际前进重置 seq 基线");
        assert!(!a.check(2, 1), "新代内重放拒绝");
        assert!(a.check(2, 2), "新代内递增");
    }

    /// ClientConfig 校验表驱动。
    #[test]
    fn client_config_validation() {
        let ok = ClientConfig::with_defaults(r"\\.\pipe\x");
        assert!(ok.validate().is_ok());
        let empty = ClientConfig {
            pipe_name: String::new(),
            ..ClientConfig::with_defaults("")
        };
        assert!(empty.validate().is_err(), "空管道名拒绝");
        let bad_hb = ClientConfig {
            heartbeat_interval: Duration::from_secs(10),
            ..ClientConfig::with_defaults(r"\\.\pipe\x")
        };
        assert!(bad_hb.validate().is_err(), "心跳 ≥ 握手步长拒绝");
    }
}
