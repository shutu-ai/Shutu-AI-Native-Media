use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ClientOptions;

use super::*;
use crate::control as ctl;
use ctl::limit::RECORD_HEADER_LEN;

/// 对照 B（修正版）：并发客户端 + 服务端先 connect() 再读。
#[tokio::test(flavor = "multi_thread")]
async fn raw_create_with_connect_echo() {
    let name = format!("\\\\.\\pipe\\shutu-raw-min-{}", std::process::id());
    let handle = ffi::create_named_pipe_w(
        &name,
        ffi::OVERLAPPED | 3u32,
        8u32,
        1,
        1024 * 1024,
        1024 * 1024,
        None,
    )
    .unwrap_or_else(|e| panic!("create: {e:?}"));
    let server =
        ffi::pipe_handle_to_tokio_server(handle).unwrap_or_else(|e| panic!("tokio: {e:?}"));

    // 并发：客户端 **立即** 打开并写入（复现 accept 竞态——服务端尚未
    // 发出 ConnectNamedPipe 时客户端已连接+写入）
    let client_task = tokio::spawn(async move {
        for _ in 0..200 {
            match ClientOptions::new().open(&name) {
                Ok(mut c) => {
                    c.write_all(b"HELLOXYZ")
                        .await
                        .unwrap_or_else(|e| panic!("client write: {e:?}"));
                    return Some(c);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => panic!("connect failed: {e}"),
            }
        }
        None
    });

    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e:?}"));
    let mut c = client_task
        .await
        .unwrap_or_else(|e| panic!("client task: {e:?}"))
        .unwrap_or_else(|| panic!("client never opened (poll loop exhausted)"));
    let (mut r, mut w) = tokio::io::split(server);
    let mut buf = [0u8; 8];
    let n = tokio::time::timeout(Duration::from_secs(2), r.read_exact(&mut buf))
        .await
        .unwrap_or_else(|e| panic!("server read timed out: {e:?}"))
        .unwrap_or_else(|e| panic!("server read failed: {e}"));
    assert_eq!(n, buf.len());
    assert_eq!(&buf, b"HELLOXYZ");

    // 反方向：服务端写 → 客户端读（tokio 双向都要通）
    w.write_all(b"WORLDABCD")
        .await
        .unwrap_or_else(|e| panic!("server write: {e:?}"));
    let mut back = [0u8; 9];
    let n = tokio::time::timeout(Duration::from_secs(2), c.read_exact(&mut back))
        .await
        .unwrap_or_else(|e| panic!("client read timed out: {e:?}"))
        .unwrap_or_else(|e| panic!("client read failed: {e}"));
    assert_eq!(n, back.len());
    assert_eq!(&back, b"WORLDABCD");
}

/// 缩短时限的测试配置（fail-closed 行为不变，测试提速）。
fn test_config(name: &str) -> ServerConfig {
    ServerConfig {
        handshake_timeout: Duration::from_secs(2),
        heartbeat_interval: Duration::from_millis(200),
        idle_timeout: Duration::from_millis(500),
        record_read_timeout: Duration::from_secs(2),
        control_rate_per_sec: 32,
        control_burst: 4,
        frame_queue_frames: 4,
        frame_queue_bytes: 1024 * 1024,
        out_buf: 1024 * 1024,
        in_buf: 1024 * 1024,
        ..ServerConfig::with_defaults(name)
    }
}

/// 连接测试客户端（服务端 accept 循环尚未就绪时重试 NotFound）。
async fn test_connect(name: &str) -> tokio::net::windows::named_pipe::NamedPipeClient {
    for _ in 0..200 {
        match ClientOptions::new().open(name) {
            Ok(c) => return c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(e) => panic!("connect failed: {e}"),
        }
    }
    panic!("pipe never appeared: {name}");
}

/// 测试用自有记录类型（WireMessage 借用自身，不便于跨 await 持有）。
#[derive(Debug, Clone, PartialEq)]
enum TestRecord {
    Control(ctl::ControlMessage),
    Frame {
        envelope: media_core::prelude::FrameEnvelope,
        payload: Vec<u8>,
    },
}

/// 读一条记录（头 + 体 → TestRecord）。
async fn read_wire(pipe: &mut tokio::net::windows::named_pipe::NamedPipeClient) -> TestRecord {
    let mut header = [0u8; RECORD_HEADER_LEN];
    pipe.read_exact(&mut header)
        .await
        .unwrap_or_else(|e| panic!("read header: {e:?}"));
    let header =
        ctl::decode_record_header(&header).unwrap_or_else(|e| panic!("decode header: {e:?}"));
    let mut body = vec![0u8; header.body_len as usize];
    pipe.read_exact(&mut body)
        .await
        .unwrap_or_else(|e| panic!("read body: {e:?}"));
    let mut full = Vec::with_capacity(RECORD_HEADER_LEN + body.len());
    full.extend_from_slice(&header.encode());
    full.extend_from_slice(&body);
    match ctl::decode_record(&full).unwrap_or_else(|e| panic!("decode record: {e:?}")) {
        ctl::WireMessage::Control(c) => TestRecord::Control(c),
        ctl::WireMessage::Frame(f) => TestRecord::Frame {
            envelope: f.envelope,
            payload: f.payload.to_vec(),
        },
    }
}

/// 合法 HELLO 记录字节。
fn hello_record(pid: u32, nonce: u64) -> Vec<u8> {
    let mut out = Vec::new();
    ctl::encode_control(
        &ctl::ControlMessage::Hello(ctl::Hello {
            proto_ver: ctl::PROTOCOL_VERSION,
            client_pid: pid,
            session_id: 1,
            client_nonce: nonce,
            track_id: 1,
        }),
        &mut out,
    )
    .unwrap_or_else(|e| panic!("encode hello: {e:?}"));
    out
}

/// 完成握手三步（正确回显 challenge）。
async fn do_handshake(pipe: &mut tokio::net::windows::named_pipe::NamedPipeClient) -> [u8; 32] {
    pipe.write_all(&hello_record(std::process::id(), 0x1234_5678))
        .await
        .unwrap_or_else(|e| panic!("send hello: {e:?}"));
    let challenge = match read_wire(pipe).await {
        TestRecord::Control(ctl::ControlMessage::HelloAck(ack)) => ack.challenge,
        other => panic!("expected HELLO_ACK, got {other:?}"),
    };
    let mut out = Vec::new();
    ctl::encode_control(
        &ctl::ControlMessage::HandshakeConfirm(ctl::HandshakeConfirm {
            client_nonce: 0x1234_5678,
            challenge_echo: challenge,
        }),
        &mut out,
    )
    .unwrap_or_else(|e| panic!("encode confirm: {e:?}"));
    pipe.write_all(&out)
        .await
        .unwrap_or_else(|e| panic!("send confirm: {e:?}"));
    challenge
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake_serving_announces_format_and_health() {
    let name = format!("\\\\.\\pipe\\shutu-t4-basic-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let fa = ctl::FormatAnnounce {
        format: media_core::prelude::EnvelopePixelFormat::Nv12,
        width: 1280,
        height: 720,
        fps_milli: 30_000,
        graph_version: 1,
        max_frame_bytes: 1_382_400,
    };
    handle.set_format(fa);

    let mut pipe = test_connect(&name).await;
    let challenge = do_handshake(&mut pipe).await;
    assert_ne!(challenge, [0u8; 32], "challenge 必须非零");

    // 握手成功 → FORMAT_ANNOUNCE + HEALTH(Serving)
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::FormatAnnounce(got)) => {
            assert_eq!(got, fa);
        }
        other => panic!("expected FORMAT_ANNOUNCE, got {other:?}"),
    }
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Health(h)) => {
            assert_eq!(h.state, ctl::HealthState::Serving);
        }
        other => panic!("expected HEALTH, got {other:?}"),
    }

    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn handshake_timeout_fails_closed() {
    let name = format!("\\\\.\\pipe\\shutu-t4-hto-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    // 不发 HELLO —— 2s 握手预算内服务端必须断连
    let start = std::time::Instant::now();
    let mut buf = [0u8; 8];
    let r = pipe.read_exact(&mut buf).await;
    assert!(r.is_err(), "服务端应在握手超时后断连");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "断连须在握手预算附近而非无限等待"
    );
    assert_eq!(handle.metrics().rejected_total, 1);
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn challenge_mismatch_rejected() {
    let name = format!("\\\\.\\pipe\\shutu-t4-chal-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    pipe.write_all(&hello_record(std::process::id(), 0x1234_5678))
        .await
        .unwrap_or_else(|e| panic!("hello: {e:?}"));
    let challenge = match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::HelloAck(a)) => a.challenge,
        other => panic!("expected HELLO_ACK, got {other:?}"),
    };
    // 错误回显
    let mut out = Vec::new();
    ctl::encode_control(
        &ctl::ControlMessage::HandshakeConfirm(ctl::HandshakeConfirm {
            client_nonce: 0x1234_5678,
            challenge_echo: [0u8; 32].map(|_| challenge[0] ^ 0xFF),
        }),
        &mut out,
    )
    .unwrap_or_else(|e| panic!("encode confirm: {e:?}"));
    pipe.write_all(&out)
        .await
        .unwrap_or_else(|e| panic!("confirm: {e:?}"));
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Error(e)) => {
            assert_eq!(e.code, ctl::err_code::CHALLENGE_MISMATCH);
        }
        other => panic!("expected ERROR, got {other:?}"),
    }
    // 断连
    let mut buf = [0u8; 8];
    assert!(pipe.read_exact(&mut buf).await.is_err(), "ERROR 后必须断连");
    assert_eq!(handle.metrics().rejected_total, 1);
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn hello_pid_mismatch_rejected() {
    let name = format!("\\\\.\\pipe\\shutu-t4-pid-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    // 谎报 PID（S3 交叉核验：HELLO.pid 必须等于管道对端真实 PID）
    pipe.write_all(&hello_record(999_999, 0x1234_5678))
        .await
        .unwrap_or_else(|e| panic!("hello: {e:?}"));
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Error(e)) => {
            assert_eq!(e.code, ctl::err_code::IDENTITY_MISMATCH);
        }
        other => panic!("expected ERROR, got {other:?}"),
    }
    let mut buf = [0u8; 8];
    assert!(pipe.read_exact(&mut buf).await.is_err());
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn frame_pump_delivers_with_full_payload() {
    let name = format!("\\\\.\\pipe\\shutu-t4-pump-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    do_handshake(&mut pipe).await;
    // 消费初始 FA/HEALTH（未设格式 → 仅 HEALTH）
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Health(h)) => {
            assert_eq!(h.state, ctl::HealthState::Serving);
        }
        other => panic!("expected HEALTH, got {other:?}"),
    }

    // 压 3 帧（NV12 4x4 最小合法 payload = w*h*3/2 = 24B）
    for seq in 1..=3u64 {
        let env = media_core::prelude::FrameEnvelope {
            seq,
            generation: 1,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Nv12,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 16,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 24,
        };
        let payload: Vec<u8> = (0..24).map(|i| (i * seq as u8).wrapping_add(1)).collect();
        let outcome = handle
            .push_frame(&env, &payload)
            .unwrap_or_else(|e| panic!("push frame: {e:?}"));
        assert_eq!(outcome.evicted, 0);
    }

    // 客户端读 3 帧：完整记录（96B envelope + 24B payload），逐字节验证
    for seq in 1..=3u64 {
        match read_wire(&mut pipe).await {
            TestRecord::Frame { envelope, payload } => {
                assert_eq!(envelope.seq, seq);
                assert_eq!(envelope.generation, 1);
                assert_eq!(payload.len(), 24, "payload 必须完整（禁止只验头部）");
                let expected: Vec<u8> = (0..24).map(|i| (i * seq as u8).wrapping_add(1)).collect();
                assert_eq!(payload, &expected[..]);
            }
            other => panic!("expected FRAME {seq}, got {other:?}"),
        }
    }
    assert_eq!(handle.metrics().delivered_total, 3);
    assert_eq!(handle.metrics().dropped_total, 0);

    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn queue_overflow_drop_oldest_counts() {
    // DropOldest 语义已由 `frame_queue_drop_oldest_semantics` 确定性覆盖；
    // e2e 版受 OS 管道缓冲（1 MiB）吸收影响无法稳定构造溢出，故本测试
    // 验证「队列上限下的端到端顺序 + 计数」这一可稳定断言的子集。
    let name = format!("\\\\.\\pipe\\shutu-t4-drop-{}", std::process::id());
    let cfg = ServerConfig {
        frame_queue_frames: 2,
        ..test_config(&name)
    };
    let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    do_handshake(&mut pipe).await;
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
        other => panic!("expected HEALTH, got {other:?}"),
    }

    let env_of = |seq: u64| media_core::prelude::FrameEnvelope {
        seq,
        generation: 1,
        pts_ns: seq * 33_333_333,
        duration_ns: 33_333_333,
        graph_version: 1,
        format: media_core::prelude::EnvelopePixelFormat::Bgra,
        width: 4,
        height: 4,
        planes: [
            media_core::prelude::PlaneLayout {
                stride: 16,
                offset: 0,
            },
            media_core::prelude::PlaneLayout::ZERO,
            media_core::prelude::PlaneLayout::ZERO,
            media_core::prelude::PlaneLayout::ZERO,
        ],
        payload_len: 64,
    };
    for seq in 1..=4u64 {
        let payload: Vec<u8> = (0..64)
            .map(|i| (i * seq as u8).wrapping_add(seq as u8))
            .collect();
        handle
            .push_frame(&env_of(seq), &payload)
            .unwrap_or_else(|e| panic!("push: {e:?}"));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // 端到端顺序断言：客户端收到的帧 seq 严格递增（无论中间是否丢帧）
    let mut got_seqs = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_millis(2000);
    while got_seqs.len() < 4 && std::time::Instant::now() < deadline {
        let msg = tokio::time::timeout(Duration::from_millis(400), read_wire(&mut pipe)).await;
        let Ok(msg) = msg else { break };
        match msg {
            TestRecord::Frame { envelope, payload } => {
                assert_eq!(payload.len(), 64);
                got_seqs.push(envelope.seq);
            }
            TestRecord::Control(_) => {}
        }
    }
    assert!(
        got_seqs.windows(2).all(|w| w[0] < w[1]),
        "送达 seq 必须单调: {got_seqs:?}"
    );
    assert!(!got_seqs.is_empty(), "至少应送达一帧");
    assert_eq!(
        handle.metrics().delivered_total,
        got_seqs.len() as u64,
        "delivered_total 必须与实际送达一致"
    );

    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn stale_frame_push_rejected() {
    let name = format!("\\\\.\\pipe\\shutu-t4-stale-{}", std::process::id());
    let (handle, _join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let env_of = |seq: u64, gen: u64| media_core::prelude::FrameEnvelope {
        seq,
        generation: gen,
        pts_ns: seq * 33_333_333,
        duration_ns: 33_333_333,
        graph_version: 1,
        format: media_core::prelude::EnvelopePixelFormat::Bgra,
        width: 4,
        height: 4,
        planes: [
            media_core::prelude::PlaneLayout {
                stride: 16,
                offset: 0,
            },
            media_core::prelude::PlaneLayout::ZERO,
            media_core::prelude::PlaneLayout::ZERO,
            media_core::prelude::PlaneLayout::ZERO,
        ],
        payload_len: 64,
    };
    let payload = [0u8; 64];
    handle
        .push_frame(&env_of(1, 1), &payload)
        .unwrap_or_else(|e| panic!("first: {e:?}"));
    handle
        .push_frame(&env_of(2, 1), &payload)
        .unwrap_or_else(|e| panic!("second: {e:?}"));
    // 同代 seq 重放（2 → 2）
    let err = match handle.push_frame(&env_of(2, 1), &payload) {
        Err(e) => e,
        Ok(_) => panic!("replay 应被拒绝"),
    };
    assert!(matches!(err, PushFrameError::StaleFrame { .. }));
    // 同代 seq 回退（2 → 1）
    let err = match handle.push_frame(&env_of(1, 1), &payload) {
        Err(e) => e,
        Ok(_) => panic!("seq 回退应被拒绝"),
    };
    assert!(matches!(err, PushFrameError::StaleFrame { .. }));
    // 代际回退（gen 1 → 0）
    let err = match handle.push_frame(&env_of(9, 0), &payload) {
        Err(e) => e,
        Ok(_) => panic!("gen 回退应被拒绝"),
    };
    assert!(matches!(err, PushFrameError::StaleFrame { .. }));
    // 代际前进允许 seq 重新计数
    handle
        .push_frame(&env_of(1, 2), &payload)
        .unwrap_or_else(|e| panic!("new gen: {e:?}"));
    handle.shutdown(ctl::ShutdownReason::Normal).await;
}

/// FrameQueue DropOldest 确定性单元测试（e2e 版受 OS 管道缓冲吸收影响，
/// 队列水位语义在此层断言：逐出最旧、计数入账、pop 顺序保留最新）。
#[test]
fn frame_queue_drop_oldest_semantics() {
    let queue = FrameQueue::new(2, 1024 * 1024);
    let metrics = ServerMetrics::default();
    let env_of = |seq: u64| media_core::prelude::FrameEnvelope {
        seq,
        generation: 1,
        pts_ns: seq * 33_333_333,
        duration_ns: 33_333_333,
        graph_version: 1,
        format: media_core::prelude::EnvelopePixelFormat::Bgra,
        width: 4,
        height: 4,
        planes: [
            media_core::prelude::PlaneLayout {
                stride: 16,
                offset: 0,
            },
            media_core::prelude::PlaneLayout::ZERO,
            media_core::prelude::PlaneLayout::ZERO,
            media_core::prelude::PlaneLayout::ZERO,
        ],
        payload_len: 64,
    };
    let payload = [0u8; 64];
    // push 1：无逐出
    let o = queue
        .push(&env_of(1), &payload, &metrics)
        .unwrap_or_else(|e| panic!("push1: {e:?}"));
    assert_eq!((o.backlog_frames, o.evicted), (1, 0));
    // push 2：到达上限
    let o = queue
        .push(&env_of(2), &payload, &metrics)
        .unwrap_or_else(|e| panic!("push2: {e:?}"));
    assert_eq!((o.backlog_frames, o.evicted), (2, 0));
    // push 3：逐出 seq1
    let o = queue
        .push(&env_of(3), &payload, &metrics)
        .unwrap_or_else(|e| panic!("push3: {e:?}"));
    assert_eq!((o.backlog_frames, o.evicted), (2, 1));
    // push 4：逐出 seq2
    let o = queue
        .push(&env_of(4), &payload, &metrics)
        .unwrap_or_else(|e| panic!("push4: {e:?}"));
    assert_eq!((o.backlog_frames, o.evicted), (2, 1));
    // dropped_total = 2
    assert_eq!(metrics.snapshot().dropped_total, 2);
    // 水位
    let (frames, bytes) = queue.levels();
    assert_eq!(frames, 2);
    assert_eq!(bytes, 2 * (ctl::limit::RECORD_HEADER_LEN + 96 + 64) as u64);
    // pop 顺序 = seq3, seq4（最旧已丢；envelope 解码后断言 seq）
    use tokio::runtime::Runtime;
    let rt = Runtime::new().unwrap_or_else(|e| panic!("rt: {e:?}"));
    rt.block_on(async {
        for expect_seq in [3u64, 4u64] {
            let rec = queue.pop().await;
            let msg = ctl::decode_record(&rec).unwrap_or_else(|e| panic!("decode: {e:?}"));
            match msg {
                ctl::WireMessage::Frame(f) => assert_eq!(f.envelope.seq, expect_seq),
                other => panic!("expected frame, got {other:?}"),
            }
        }
    });
}

#[tokio::test]
async fn shutdown_sends_record_then_closes() {
    let name = format!("\\\\.\\pipe\\shutu-t4-shdn-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    do_handshake(&mut pipe).await;
    // 先 drain 初始 HEALTH
    let _ = tokio::time::timeout(Duration::from_millis(500), read_wire(&mut pipe)).await;
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Shutdown(s)) => {
            assert_eq!(s.reason, ctl::ShutdownReason::Normal);
        }
        other => panic!("expected SHUTDOWN, got {other:?}"),
    }
    // SHUTDOWN 后服务端关闭连接：后续读取必然以 EOF 终止，不得再有数据
    let mut buf = [0u8; 8];
    match tokio::time::timeout(Duration::from_millis(1000), pipe.read_exact(&mut buf)).await {
        Err(_) => panic!("SHUTDOWN 后连接未在 1s 内关闭"),
        Ok(Ok(n)) => panic!("SHUTDOWN 后仍有 {n} 字节后续数据"),
        Ok(Err(e)) => assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof, "应以 EOF 关闭"),
    }
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    assert_eq!(handle.metrics().active_sessions, 0);
}

#[tokio::test]
async fn idle_timeout_in_serving_fails_closed() {
    let name = format!("\\\\.\\pipe\\shutu-t4-idle-{}", std::process::id());
    let cfg = ServerConfig {
        idle_timeout: Duration::from_millis(300),
        ..test_config(&name)
    };
    let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    do_handshake(&mut pipe).await;
    // 握手后静默（不心跳）——500ms 内必须被断连
    let start = std::time::Instant::now();
    let mut buf = [0u8; 8];
    // 写任务会先发 HEARTBEAT——全部读完直到 EOF
    loop {
        let n = pipe
            .read(&mut buf)
            .await
            .unwrap_or_else(|e| panic!("read heartbeat: {e:?}"));
        if n == 0 {
            break;
        }
    }
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "空闲断连必须及时: {:?}",
        start.elapsed()
    );
    assert_eq!(handle.metrics().rejected_total, 1);
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn heartbeat_sent_periodically() {
    let name = format!("\\\\.\\pipe\\shutu-t4-hb-{}", std::process::id());
    let cfg = ServerConfig {
        heartbeat_interval: Duration::from_millis(100),
        ..test_config(&name)
    };
    let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    do_handshake(&mut pipe).await;
    // 首条为初始 HEALTH；随后应在 ~200ms 内见到 HEARTBEAT
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
        other => panic!("expected HEALTH, got {other:?}"),
    }
    let got = tokio::time::timeout(Duration::from_millis(1500), async {
        loop {
            match read_wire(&mut pipe).await {
                TestRecord::Control(ctl::ControlMessage::Heartbeat(hb)) => return hb,
                TestRecord::Control(_) => continue,
                TestRecord::Frame { .. } => continue,
            }
        }
    })
    .await
    .unwrap_or_else(|e| panic!("no heartbeat within 1.5s: {e:?}"));
    assert_eq!(got.counter, 1);
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn format_change_announced_mid_session() {
    let name = format!("\\\\.\\pipe\\shutu-t4-fmt-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe = test_connect(&name).await;
    do_handshake(&mut pipe).await;
    match read_wire(&mut pipe).await {
        TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
        other => panic!("expected HEALTH, got {other:?}"),
    }
    let fa = ctl::FormatAnnounce {
        format: media_core::prelude::EnvelopePixelFormat::Bgra,
        width: 1920,
        height: 1080,
        fps_milli: 30_000,
        graph_version: 2,
        max_frame_bytes: 8_294_400,
    };
    handle.set_format(fa);
    match tokio::time::timeout(Duration::from_secs(2), read_wire(&mut pipe))
        .await
        .unwrap_or_else(|e| panic!("FA timeout: {e:?}"))
    {
        TestRecord::Control(ctl::ControlMessage::FormatAnnounce(got)) => {
            assert_eq!(got, fa);
        }
        other => panic!("expected FORMAT_ANNOUNCE, got {other:?}"),
    }
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

#[tokio::test]
async fn config_validation_rejects_zero() {
    let mut cfg = test_config("x");
    cfg.idle_timeout = Duration::ZERO;
    assert!(cfg.validate().is_err());
    cfg = test_config("x");
    cfg.frame_queue_frames = 0;
    assert!(cfg.validate().is_err());
    cfg = test_config("x");
    cfg.pipe_name = String::new();
    assert!(cfg.validate().is_err());
    cfg = test_config("x");
    cfg.max_sessions = 0;
    assert!(cfg.validate().is_err());
}

/// KI-G0-2 单元级证明（M1-T6 多会话扇出）：两个客户端同时握手并消费，
/// 同一批帧双方都完整收到（广播语义，非竞争消费），delivered 按
/// 「每会话每帧一条」计账。
#[tokio::test(flavor = "multi_thread")]
async fn two_sessions_both_receive_frames() {
    let name = format!("\\\\.\\pipe\\shutu-t6-dual-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe_a = test_connect(&name).await;
    do_handshake(&mut pipe_a).await;
    let mut pipe_b = test_connect(&name).await;
    do_handshake(&mut pipe_b).await;
    // 双方各消费初始 HEALTH
    for pipe in [&mut pipe_a, &mut pipe_b] {
        match read_wire(pipe).await {
            TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
            other => panic!("expected HEALTH, got {other:?}"),
        }
    }
    assert_eq!(handle.metrics().active_sessions, 2);

    // 压 3 帧（NV12 4x4）
    for seq in 1..=3u64 {
        let env = media_core::prelude::FrameEnvelope {
            seq,
            generation: 1,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Nv12,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 16,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 24,
        };
        let payload: Vec<u8> = (0..24).map(|i| (i * seq as u8).wrapping_add(1)).collect();
        handle
            .push_frame(&env, &payload)
            .unwrap_or_else(|e| panic!("push {seq}: {e:?}"));
    }

    // 双方都必须完整收到 3 帧（广播，非轮流分配）。HEARTBEAT 等控制记录可能夹在
    // 帧之间（负载下握手到推帧超过 200ms 就会出现）——必须跳过而不是占一个帧位：
    // 早期写法「for seq in 1..=3 { 读一条 }」把心跳当成了帧位，在全量测试并发时
    // 约 1/8 的轮次误报「seq=1 twice」（2026-11-24，诊断后确认服务端无重复帧）。
    for (tag, pipe) in [('a', &mut pipe_a), ('b', &mut pipe_b)] {
        let mut seqs: Vec<u64> = Vec::new();
        while seqs.len() < 3 {
            match read_wire(pipe).await {
                TestRecord::Frame { envelope, payload } => {
                    assert_eq!(payload.len(), 24);
                    seqs.push(envelope.seq);
                }
                TestRecord::Control(_) => {}
            }
        }
        assert_eq!(seqs, vec![1, 2, 3], "会话 {tag}: 每会话独立序号流");
    }
    assert_eq!(
        handle.metrics().delivered_total,
        6,
        "delivered = 每会话每帧一条（3 帧 × 2 会话）"
    );
    assert_eq!(handle.metrics().dropped_total, 0);

    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

/// 会话死亡（对端断开）后服务端必须能再次接受新连接。
///
/// 真机背景（2026-11-24 trace 取证）：生产者的唯一会话结束后监听消失，后续客户端
/// 29 分钟 err=2。单元层这个场景一直是通的——真机根因是显式 DACL 未授服务端自身
/// （见 `startup_fails_fast_when_dacl_lacks_server_create_instance`）；本测试固化
/// 「会话结束后可再接入」这一行为本身。
#[tokio::test(flavor = "multi_thread")]
async fn reaccepts_new_client_after_session_ends() {
    let name = format!("\\\\.\\pipe\\shutu-t6-reaccept-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));

    let small_frame = |seq: u64| -> (media_core::prelude::FrameEnvelope, Vec<u8>) {
        let env = media_core::prelude::FrameEnvelope {
            seq,
            generation: 1,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Nv12,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 16,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 24,
        };
        (env, vec![seq as u8; 24])
    };

    // 会话 A：握手 → 收 1 帧 → 硬断开（等价于相机应用暂停杀会话）
    {
        let mut pipe_a = test_connect(&name).await;
        do_handshake(&mut pipe_a).await;
        loop {
            match read_wire(&mut pipe_a).await {
                TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
                TestRecord::Control(_) => {}
                TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
            }
        }
        let (env, payload) = small_frame(1);
        handle
            .push_frame(&env, &payload)
            .unwrap_or_else(|e| panic!("push A: {e:?}"));
        loop {
            match read_wire(&mut pipe_a).await {
                TestRecord::Frame { envelope, payload } => {
                    assert_eq!(envelope.seq, 1);
                    assert_eq!(payload.len(), 24);
                    break;
                }
                TestRecord::Control(_) => {}
            }
        }
        // drop = 管道句柄关闭（服务端 write 将失败）
    }

    // 等服务端会话任务收尾归零
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().active_sessions != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "会话 A 未在 2s 内结束"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 会话 B：必须能重新连接（真机此处持续 err=2 = 监听已死）
    let mut pipe_b = test_connect(&name).await;
    do_handshake(&mut pipe_b).await;
    loop {
        match read_wire(&mut pipe_b).await {
            TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
            TestRecord::Control(_) => {}
            TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
        }
    }
    let (env, payload) = small_frame(2);
    handle
        .push_frame(&env, &payload)
        .unwrap_or_else(|e| panic!("push B: {e:?}"));
    loop {
        match read_wire(&mut pipe_b).await {
            TestRecord::Frame { envelope, payload } => {
                assert_eq!(envelope.seq, 2, "新会话必须收到新帧");
                assert_eq!(payload.len(), 24);
                break;
            }
            TestRecord::Control(_) => {}
        }
    }

    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

/// 启动自检（真机 2026-11-24 根因）：显式保护 DACL 若未授予服务端自身
/// FILE_CREATE_PIPE_INSTANCE，首实例之后的实例一律 ACCESS_DENIED——服务端在
/// 首个会话结束后永久失聪（11-17 与 11-24 两次客户端 err=2 风暴同源）。
/// `spawn_server` 必须**同步**拒绝启动并给出可操作错误：错误若经 JoinHandle
/// 异步浮现，bin 的「等首会话」循环会把它变成一句不相干的超时（真机实证）。
///
/// DACL 只授 LocalService：任何以普通用户/提升管理员/SYSTEM 运行的测试进程
/// 令牌都不在其中（负向结果与运行身份无关）。
#[tokio::test(flavor = "multi_thread")]
async fn startup_fails_fast_when_dacl_lacks_server_create_instance() {
    let name = format!("\\\\.\\pipe\\shutu-t6-dacl-neg-{}", std::process::id());
    let mut cfg = test_config(&name);
    cfg.sddl = Some("D:P(A;;GA;;;LS)".to_string()); // 仅客户端身份，无服务端自身
    let msg = match spawn_server(cfg) {
        Ok(_) => panic!("DACL 缺服务端 ACE 时不得成功启动"),
        Err(m) => m,
    };
    assert!(
        msg.contains("FILE_CREATE_PIPE_INSTANCE"),
        "错误须指明缺的权限位: {msg}"
    );
}

/// S3 抢占防护回归：同名服务端已在监听时，第二个 `spawn_server` 必须同步
/// 拒绝（FIRST_PIPE_INSTANCE → ACCESS_DENIED），不得降级为连接既有实例，
/// 也不得在后台无限重试成「看似在跑」。
#[tokio::test(flavor = "multi_thread")]
async fn startup_refuses_when_pipe_name_is_already_in_use() {
    let name = format!("\\\\.\\pipe\\shutu-t6-squat-{}", std::process::id());
    let (first, join_first) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("first: {e:?}"));
    let msg = match spawn_server(test_config(&name)) {
        Ok(_) => panic!("同名第二服务端不得启动"),
        Err(m) => m,
    };
    assert!(
        msg.contains("already in use"),
        "错误须指明名称已被占用: {msg}"
    );
    first.shutdown(ctl::ShutdownReason::Normal).await;
    join_first
        .await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

/// 补正的充分性：DACL = 客户端身份（LocalService）+ **服务端自身 SID 的 GRGW**。
/// 此配置下后续实例必须可建，会话 A 结束后会话 B 必须可接入——即 ADR-012 S2
/// 「仅授客户端身份」的 DACL 需要补上服务端自身这一条。
#[tokio::test(flavor = "multi_thread")]
async fn protected_dacl_with_server_ace_serves_session_churn() {
    let name = format!("\\\\.\\pipe\\shutu-t6-dacl-pos-{}", std::process::id());
    let sid =
        ffi::process_sid_string(std::process::id()).unwrap_or_else(|e| panic!("own sid: {e:?}"));
    let mut cfg = test_config(&name);
    cfg.sddl = Some(format!("D:P(A;;GA;;;LS)(A;;GRGW;;;{sid})"));
    let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));

    // 会话 A：握手 → 收初始 HEALTH → 断开
    let mut pipe_a = test_connect(&name).await;
    do_handshake(&mut pipe_a).await;
    loop {
        match read_wire(&mut pipe_a).await {
            TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
            TestRecord::Control(_) => {}
            TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
        }
    }
    drop(pipe_a);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().active_sessions != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "会话 A 未在 2s 内结束"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 会话 B：后续实例可建 ⇒ 可再次接入
    let mut pipe_b = test_connect(&name).await;
    do_handshake(&mut pipe_b).await;
    loop {
        match read_wire(&mut pipe_b).await {
            TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
            TestRecord::Control(_) => {}
            TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
        }
    }

    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

/// OS 行为固化（真机 2026-11-24 纠错）：服务端自身**仅**得 `0x4`
/// （FILE_CREATE_PIPE_INSTANCE）**不够**——创建后续实例时内核按该句柄申请的
/// 完整权限（PIPE_ACCESS_DUPLEX ⇒ FILE_GENERIC_READ|FILE_GENERIC_WRITE）校验。
/// 服务端自身需要 GRGW（其中已含 0x4）。此前「0x4 单条 ACE 即足够」的单元
/// 结论是假阳性（同 SID 的另一条读写 ACE 补齐了其余位），被真机自检推翻。
#[tokio::test(flavor = "multi_thread")]
async fn server_ace_with_create_instance_bit_alone_is_not_enough() {
    let name = format!("\\\\.\\pipe\\shutu-t6-dacl-4only-{}", std::process::id());
    let sid =
        ffi::process_sid_string(std::process::id()).unwrap_or_else(|e| panic!("own sid: {e:?}"));
    let mut cfg = test_config(&name);
    cfg.sddl = Some(format!("D:P(A;;GA;;;LS)(A;;0x4;;;{sid})"));
    let msg = match spawn_server(cfg) {
        Ok(_) => panic!("仅 0x4 的服务端 ACE 不应通过自检（与真机结果矛盾）"),
        Err(m) => m,
    };
    assert!(
        msg.contains("FILE_CREATE_PIPE_INSTANCE"),
        "错误须指明权限位: {msg}"
    );
}

/// 编码失败（输入违约）不得推进全局单调锚（代码审查发现 2026-11-24）：
/// 生产者推一帧坏载荷得到 `Encode` 后，用同一 (generation, seq) 重推合法
/// 载荷必须被接受，而不是因锚已前移被误判为 `StaleFrame`——没有任何会话
/// 收到过那一帧，锚没有理由移动。
#[tokio::test(flavor = "multi_thread")]
async fn encode_failure_does_not_advance_the_monotonic_anchor() {
    let name = format!("\\\\.\\pipe\\shutu-t6-anchor-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));

    let frame = |seq: u64| -> FrameEnvelope {
        FrameEnvelope {
            seq,
            generation: 1,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Nv12,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 16,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 24,
        }
    };
    let payload = [0x5Au8; 24];

    handle
        .push_frame(&frame(1), &payload)
        .unwrap_or_else(|e| panic!("push seq1: {e:?}"));
    let bad = match handle.push_frame(&frame(2), &payload[..payload.len() - 1]) {
        Err(e) => e,
        Ok(_) => panic!("载荷长度不符必须报 Encode"),
    };
    assert!(matches!(bad, PushFrameError::Encode(_)), "{bad:?}");
    handle
        .push_frame(&frame(2), &payload)
        .unwrap_or_else(|e| panic!("同一 (gen,seq) 的合法重推被拒: {e:?}"));

    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

/// 孤儿队列回收（代码审查 2026-11-24）：注册表里只剩自己那份 `Arc` 的队列
/// 必须被清掉；仍被会话持有的队列必须保留。
#[tokio::test(flavor = "multi_thread")]
async fn reap_removes_only_orphan_queues() {
    let name = format!("\\\\.\\pipe\\shutu-t6-reap-{}", std::process::id());
    let (handle, join) =
        spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));

    let live = Arc::new(FrameQueue::new(4, 1024));
    {
        let mut sessions = handle
            .shared
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        sessions.push(live.clone());
        sessions.push(Arc::new(FrameQueue::new(4, 1024))); // 孤儿：无其他持有者
    }
    assert_eq!(handle.registered_sessions(), 2);

    handle.shared.reap_orphan_queues();

    assert_eq!(
        handle.registered_sessions(),
        1,
        "孤儿队列被清、存活队列保留"
    );
    {
        let remaining = handle
            .shared
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert!(Arc::ptr_eq(&remaining[0], &live));
    }
    // 测试夹具清理：移除人为放入的队列再关停。
    handle
        .shared
        .sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

/// ADR-014 D4：给出显式 SDDL 时，生产者给**自己的进程 DACL** 追加「仅
/// PROCESS_QUERY_LIMITED_INFORMATION」的 ACE（授予对象 = 该 SDDL 中的客户端身份），
/// 使 Frame Server 能核验本进程的映像名——否则在默认部署（令牌默认 DACL）下，
/// ADR-012 S3 的客户端映像核验只能 fail-open。
#[tokio::test(flavor = "multi_thread")]
async fn explicit_sddl_grants_pipe_clients_query_access_on_own_process() {
    use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION as QUERY;
    let name = format!("\\\\.\\pipe\\shutu-t6-selfgrant-{}", std::process::id());
    let sid =
        ffi::process_sid_string(std::process::id()).unwrap_or_else(|e| panic!("own sid: {e:?}"));
    let nobody = "S-1-5-99-424242-777"; // 只出现在本测试的 SDDL 里
    let cfg = ServerConfig {
        sddl: Some(format!("D:P(A;;GRGW;;;{nobody})(A;;GRGW;;;{sid})")),
        ..test_config(&name)
    };
    assert_eq!(
        ffi::process_dacl_grant_count(nobody, QUERY).unwrap_or_else(|e| panic!("{e:?}")),
        0
    );

    let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));

    assert_eq!(
        ffi::process_dacl_grant_count(nobody, QUERY).unwrap_or_else(|e| panic!("{e:?}")),
        1,
        "SDDL 里的客户端身份应能在本进程上取得 PROCESS_QUERY_LIMITED_INFORMATION"
    );
    assert_eq!(
        ffi::process_dacl_grant_count(nobody, QUERY | 0x0008_0000)
            .unwrap_or_else(|e| panic!("{e:?}")),
        0,
        "不得附带 WRITE_DAC 等其他权限"
    );
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}

/// 超过 max_sessions 的多余连接被立即拒绝（EOF），既有会话不受影响。
#[tokio::test(flavor = "multi_thread")]
async fn max_sessions_rejects_excess() {
    let name = format!("\\\\.\\pipe\\shutu-t6-cap-{}", std::process::id());
    let cfg = ServerConfig {
        max_sessions: 1,
        ..test_config(&name)
    };
    let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut pipe_a = test_connect(&name).await;
    do_handshake(&mut pipe_a).await;
    // 第二个客户端：连接 → 超上限 → 立即 EOF
    let mut pipe_b = test_connect(&name).await;
    let mut buf = [0u8; 8];
    let r = tokio::time::timeout(Duration::from_millis(1500), pipe_b.read(&mut buf)).await;
    match r {
        Ok(Ok(0)) | Ok(Err(_)) => {} // EOF 或断连错误都算拒绝
        Ok(Ok(n)) => panic!("超上限连接不应收到数据（收到 {n} 字节）"),
        Err(_) => panic!("超上限连接未在 1.5s 内被拒绝"),
    }
    assert_eq!(handle.metrics().rejected_total, 1);
    // 既有会话仍可正常收帧
    let env = media_core::prelude::FrameEnvelope {
        seq: 1,
        generation: 1,
        pts_ns: 33_333_333,
        duration_ns: 33_333_333,
        graph_version: 1,
        format: media_core::prelude::EnvelopePixelFormat::Nv12,
        width: 4,
        height: 4,
        planes: [
            media_core::prelude::PlaneLayout {
                stride: 4,
                offset: 0,
            },
            media_core::prelude::PlaneLayout {
                stride: 4,
                offset: 16,
            },
            media_core::prelude::PlaneLayout::ZERO,
            media_core::prelude::PlaneLayout::ZERO,
        ],
        payload_len: 24,
    };
    handle
        .push_frame(&env, &[0u8; 24])
        .unwrap_or_else(|e| panic!("push: {e:?}"));
    // drain 控制消息直到收到该帧
    let deadline = std::time::Instant::now() + Duration::from_millis(1500);
    let mut got_frame = false;
    while !got_frame && std::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), read_wire(&mut pipe_a)).await {
            Ok(TestRecord::Frame { envelope, .. }) => {
                assert_eq!(envelope.seq, 1);
                got_frame = true;
            }
            Ok(TestRecord::Control(_)) => {}
            Err(_) => break,
        }
    }
    assert!(got_frame, "既有会话必须继续收帧");
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    join.await
        .unwrap_or_else(|e| panic!("join: {e:?}"))
        .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
}
