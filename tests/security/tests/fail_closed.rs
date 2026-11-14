//! P1-1 §4-6~§4-8：握手强制、fail-closed 模糊矩阵、会话方向违约。
//!
//! 伪造服务端（raw NamedPipeServer）驱动真实 [`PipeClient`]：
//! 每个非法向量都必须**有界**地以 ServerViolation / ServerError / EOF 断开
//! 收尾（绝不 panic、绝不无限等待、绝不静默吞掉）；数据面 seq 重放按
//! 契约降级为 invalid_total（容忍）而协议面违约 fail-closed（断开）。
//!
//! §4-7 诚实性说明（对应 threat-model B1）：客户端对 challenge 仅做**回显**，
//! 不将其视为对端身份凭据；客户端信任边界 = OS DACL（连接授权）+
//! HELLO_ACK server_pid 与管道对端 PID 交叉核验 + 服务端映像名核验。
//! 本文件的向量与断言固定该语义。

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::time::Instant;

use device_bridge::client::{ClientConfig, ClientEnd, ClientStats, PipeClient};
use device_bridge::control as ctl;
use device_bridge::ffi;
use media_core::prelude::{EnvelopePixelFormat, FrameEnvelope, PlaneLayout};

/// 进程内唯一测试管道名。
fn test_name(suffix: &str) -> String {
    format!(r"\\.\pipe\shutu-t7-{suffix}-{}", std::process::id())
}

/// 4×4 BGRA 信封（payload_len 可变——几何校验只要求 ≥ 必需字节）。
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

/// 建立单个 tokio 服务端实例（自 SID GRGW——本进程客户端可连）。
fn spawn_rig(name: &str) -> NamedPipeServer {
    let sid = ffi::process_sid_string(std::process::id()).unwrap_or_else(|e| panic!("sid: {e}"));
    let sddl = format!("D:P(A;;GRGW;;;{sid})");
    let handle = ffi::create_named_pipe_w(
        name,
        ffi::OVERLAPPED | 3u32,
        0u32,
        1,
        1024 * 1024,
        1024 * 1024,
        Some(&sddl),
    )
    .unwrap_or_else(|e| panic!("create: {e}"));
    ffi::pipe_handle_to_tokio_server(handle).unwrap_or_else(|e| panic!("tokio: {e}"))
}

/// 客户端配置（进程内伪造服务端 → 映像核验关闭；时限全部缩短）。
fn client_cfg(name: &str) -> ClientConfig {
    ClientConfig {
        server_image_hint: None,
        handshake_timeout: Duration::from_secs(2),
        heartbeat_interval: Duration::from_millis(100),
        record_read_timeout: Duration::from_secs(1),
        connect_retries: 100,
        connect_retry_interval: Duration::from_millis(10),
        ..ClientConfig::with_defaults(name)
    }
}

/// 客户端任务：连接 + 接收循环（8s 硬上限——所有向量必须在此之前有界收尾）。
async fn client_result(name: String) -> Result<(ClientEnd, ClientStats), String> {
    let mut client = PipeClient::new(client_cfg(&name)).map_err(|e| format!("new: {e}"))?;
    client.connect().await?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut noop = |_e: &FrameEnvelope, _p: &[u8], _q: u64| {};
    let end = client.run(Some(deadline.into_std()), &mut noop).await?;
    Ok((end, client.stats()))
}

/// 服务端侧单条记录读取（头 + 体 → 解码 → 控制消息）。
async fn read_msg(server: &mut NamedPipeServer) -> ctl::ControlMessage {
    let mut header = [0u8; ctl::limit::RECORD_HEADER_LEN];
    server
        .read_exact(&mut header)
        .await
        .unwrap_or_else(|e| panic!("server read header: {e}"));
    let hdr = ctl::decode_record_header(&header).unwrap_or_else(|e| panic!("hdr: {e:?}"));
    let mut body = vec![0u8; hdr.body_len as usize];
    server
        .read_exact(&mut body)
        .await
        .unwrap_or_else(|e| panic!("server read body: {e}"));
    let mut full = Vec::with_capacity(header.len() + body.len());
    full.extend_from_slice(&header);
    full.extend_from_slice(&body);
    match ctl::decode_record(&full).unwrap_or_else(|e| panic!("decode: {e:?}")) {
        ctl::WireMessage::Control(c) => c,
        ctl::WireMessage::Frame(_) => panic!("握手期不允许帧"),
    }
}

async fn write_msg(server: &mut NamedPipeServer, msg: &ctl::ControlMessage) {
    let mut out = Vec::new();
    ctl::encode_control(msg, &mut out).unwrap_or_else(|e| panic!("encode: {e:?}"));
    server
        .write_all(&out)
        .await
        .unwrap_or_else(|e| panic!("server write: {e}"));
}

/// 合法 HELLO_ACK（server_pid = 本进程——与管道对端一致；版本可注入）。
fn ack_of(proto_ver: u16, server_pid: u32) -> ctl::ControlMessage {
    ctl::ControlMessage::HelloAck(ctl::HelloAck {
        proto_ver,
        server_pid,
        server_nonce: 0x1234_5678_9ABC_DEF0,
        challenge: [0x77u8; 32],
    })
}

/// 驱动完整握手（HELLO → ACK → CONFIRM），并断言回显逐字节正确。
/// 返回完成握手后的服务端句柄（供后续喂向量）。
async fn handshake(server: &mut NamedPipeServer, ack: ctl::ControlMessage) {
    match read_msg(server).await {
        ctl::ControlMessage::Hello(_) => {}
        other => panic!("期待 HELLO，得到 {other:?}"),
    }
    write_msg(server, &ack).await;
    let confirm = read_msg(server).await;
    let ctl::ControlMessage::HandshakeConfirm(c) = confirm else {
        panic!("期待 HANDSHAKE_CONFIRM，得到 {confirm:?}");
    };
    assert_eq!(c.challenge_echo, [0x77u8; 32], "challenge 必须逐字节回显");
}

/// 有界 join 客户端任务（防挂死兜底）。
async fn bounded_join(
    task: tokio::task::JoinHandle<Result<(ClientEnd, ClientStats), String>>,
) -> Result<(ClientEnd, ClientStats), String> {
    match tokio::time::timeout(Duration::from_secs(10), task).await {
        Err(_) => panic!("客户端任务 10s 未收尾——违反有界性"),
        Ok(j) => j.unwrap_or_else(|e| panic!("join: {e}")),
    }
}

// —— §4-8：非法版本 fail-closed ——

/// HELLO_ACK 宣告不兼容协议版本 → 客户端必须拒绝握手（fail-closed）。
/// M1-T4 §4-8「不合法版本 fail-closed」的握手层向量。
#[tokio::test]
async fn handshake_rejects_incompatible_ack_version() {
    let name = test_name("ack-version");
    let mut server = spawn_rig(&name);
    let task = tokio::spawn(client_result(name.clone()));
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    match read_msg(&mut server).await {
        ctl::ControlMessage::Hello(_) => {}
        other => panic!("期待 HELLO，得到 {other:?}"),
    }
    // 版本注入必须走字节补丁：encode_control 对非法版本 fail-closed（编码层
    // 拒编）——恰好证明契约层单点强制；真实攻击者绕过编码器直接写字节，
    // 因此客户端必须在解码层同样 fail-closed。
    let mut wire = Vec::new();
    ctl::encode_control(
        &ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
        &mut wire,
    )
    .unwrap_or_else(|e| panic!("encode: {e:?}"));
    // HELLO_ACK 体首字段 = proto_ver（u16 LE）——补丁为 999
    assert!(wire.len() > ctl::limit::RECORD_HEADER_LEN + 2);
    let body_start = ctl::limit::RECORD_HEADER_LEN;
    wire[body_start..body_start + 2].copy_from_slice(&999u16.to_le_bytes());
    server
        .write_all(&wire)
        .await
        .unwrap_or_else(|e| panic!("feed: {e}"));
    let res = bounded_join(task).await;
    match res {
        Err(msg) => assert!(
            msg.to_lowercase().contains("version") || msg.contains("握手"),
            "拒绝理由应指向版本不匹配: {msg}"
        ),
        Ok((end, _)) => panic!("非法版本握手必须失败，实际进入接收循环: {end:?}"),
    }
}

/// HELLO_ACK 的 server_pid 与管道对端 PID 不一致 → 拒绝（S3 冒名向量，
/// 固化既有行为的守卫）。
#[tokio::test]
async fn handshake_rejects_ack_pid_mismatch() {
    let name = test_name("ack-pid");
    let mut server = spawn_rig(&name);
    let task = tokio::spawn(client_result(name.clone()));
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    match read_msg(&mut server).await {
        ctl::ControlMessage::Hello(_) => {}
        other => panic!("期待 HELLO，得到 {other:?}"),
    }
    let impostor_pid = std::process::id().wrapping_add(999_999);
    write_msg(&mut server, &ack_of(ctl::PROTOCOL_VERSION, impostor_pid)).await;
    let res = bounded_join(task).await;
    match res {
        Err(msg) => assert!(
            msg.contains("pid mismatch"),
            "拒绝理由应指向 PID 不一致: {msg}"
        ),
        Ok((end, _)) => panic!("冒名 PID 握手必须失败: {end:?}"),
    }
}

// —— §4-8：非法长度 / 版本 / 消息类型 fail-closed（协议面 → 断开）——

/// 头层模糊矩阵：超限体长 / 错误头版本 / 未知 kind → ServerViolation 断开。
#[tokio::test]
async fn fuzz_header_fail_closed() {
    for (label, name_suffix, header_bytes) in [
        (
            "body_len 超限",
            "oversize",
            ctl::RecordHeader {
                body_len: u32::MAX,
                kind: ctl::kind::HEARTBEAT,
                header_version: ctl::PROTOCOL_VERSION,
            }
            .encode()
            .to_vec(),
        ),
        (
            "头版本非法",
            "hdr-version",
            ctl::RecordHeader {
                body_len: 16,
                kind: ctl::kind::HEARTBEAT,
                header_version: 9,
            }
            .encode()
            .to_vec(),
        ),
        (
            "未知 kind",
            "unknown-kind",
            ctl::RecordHeader {
                body_len: 8,
                kind: 0x7FFF,
                header_version: ctl::PROTOCOL_VERSION,
            }
            .encode()
            .to_vec(),
        ),
    ] {
        let name = test_name(name_suffix);
        let mut server = spawn_rig(&name);
        let task = tokio::spawn(client_result(name.clone()));
        server
            .connect()
            .await
            .unwrap_or_else(|e| panic!("connect: {e}"));
        handshake(
            &mut server,
            ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
        )
        .await;
        server
            .write_all(&header_bytes)
            .await
            .unwrap_or_else(|e| panic!("feed: {e}"));
        let Ok((end, _)) = bounded_join(task).await else {
            panic!("{label}: 客户端任务异常失败")
        };
        assert!(
            matches!(end, ClientEnd::ServerViolation(_)),
            "{label}: 必须 ServerViolation 断开，实际 {end:?}"
        );
    }
}

/// 帧层绑定违约：body_len ≠ 96 + payload_len → ServerViolation 断开
/// （全载荷校验——不得只看头部，M1-T4 §2）。
#[tokio::test]
async fn fuzz_frame_body_binding_fail_closed() {
    let name = test_name("frame-binding");
    let mut server = spawn_rig(&name);
    let task = tokio::spawn(client_result(name.clone()));
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    handshake(
        &mut server,
        ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
    )
    .await;
    // envelope 声称 64B payload（4×4 BGRA 几何必需），记录体却只携带 32B
    // —— body_len ≠ 96 + payload_len 绑定违约
    let env = env_of(1, 1, 64);
    let header96 = env.encode_header().unwrap_or_else(|e| panic!("hdr96: {e}"));
    let mut feed = Vec::new();
    let hdr = ctl::RecordHeader {
        body_len: (96 + 32) as u32,
        kind: ctl::kind::FRAME,
        header_version: ctl::PROTOCOL_VERSION,
    };
    feed.extend_from_slice(&hdr.encode());
    feed.extend_from_slice(&header96);
    feed.extend_from_slice(&[0u8; 32]);
    server
        .write_all(&feed)
        .await
        .unwrap_or_else(|e| panic!("feed: {e}"));
    let Ok((end, _)) = bounded_join(task).await else {
        panic!("帧体绑定: 客户端任务异常失败")
    };
    assert!(
        matches!(end, ClientEnd::ServerViolation(_)),
        "帧体绑定违约必须 ServerViolation，实际 {end:?}"
    );
}

/// 截断记录（半 payload 后 EOF）→ Disconnected（EOF 路径，有界）。
#[tokio::test]
async fn truncated_record_ends_with_eof() {
    let name = test_name("truncated");
    let mut server = spawn_rig(&name);
    let task = tokio::spawn(client_result(name.clone()));
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    handshake(
        &mut server,
        ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
    )
    .await;
    let env = env_of(1, 1, 64);
    let header96 = env.encode_header().unwrap_or_else(|e| panic!("hdr96: {e}"));
    let mut feed = Vec::new();
    let hdr = ctl::RecordHeader {
        body_len: (96 + 64) as u32,
        kind: ctl::kind::FRAME,
        header_version: ctl::PROTOCOL_VERSION,
    };
    feed.extend_from_slice(&hdr.encode());
    feed.extend_from_slice(&header96);
    feed.extend_from_slice(&[0u8; 8]); // 只写一半 payload
    server
        .write_all(&feed)
        .await
        .unwrap_or_else(|e| panic!("feed: {e}"));
    drop(server); // 立即断开 → 客户端 read_exact(body) 得 EOF
    let Ok((end, _)) = bounded_join(task).await else {
        panic!("截断记录: 客户端任务异常失败")
    };
    assert!(
        matches!(end, ClientEnd::Disconnected(_)),
        "截断记录必须以 EOF 断开收尾，实际 {end:?}"
    );
}

// —— §4-8：方向违约与错误顺序 ——

/// 握手完成后服务端发 HELLO_ACK（方向违约）→ ServerViolation 断开。
#[tokio::test]
async fn post_handshake_hello_ack_is_direction_violation() {
    let name = test_name("direction");
    let mut server = spawn_rig(&name);
    let task = tokio::spawn(client_result(name.clone()));
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    handshake(
        &mut server,
        ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
    )
    .await;
    write_msg(
        &mut server,
        &ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
    )
    .await;
    let Ok((end, _)) = bounded_join(task).await else {
        panic!("方向违约: 客户端任务异常失败")
    };
    assert!(
        matches!(end, ClientEnd::ServerViolation(_)),
        "方向违约必须 ServerViolation，实际 {end:?}"
    );
}

/// 服务端 ERROR 记录 → ServerError(code)（非崩溃、非 violation）。
#[tokio::test]
async fn error_record_yields_server_error_end() {
    let name = test_name("error-record");
    let mut server = spawn_rig(&name);
    let task = tokio::spawn(client_result(name.clone()));
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    handshake(
        &mut server,
        ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
    )
    .await;
    write_msg(
        &mut server,
        &ctl::ControlMessage::Error(ctl::ErrorMsg {
            code: ctl::err_code::BAD_LENGTH,
            context_seq: 0,
        }),
    )
    .await;
    let Ok((end, _)) = bounded_join(task).await else {
        panic!("ERROR 记录: 客户端任务异常失败")
    };
    assert!(
        matches!(end, ClientEnd::ServerError(code) if code == ctl::err_code::BAD_LENGTH),
        "ERROR 记录必须 ServerError(BAD_LENGTH)，实际 {end:?}"
    );
}

// —— 数据面重放：契约容忍（invalid_total），连接不断 ——

/// 同代 seq 重放 → invalid_total++（容忍）；后续新 seq 正常投递；
/// 连接保持（数据面降级 ≠ 协议面违约，ADR-011 语义）。
#[tokio::test]
async fn frame_seq_replay_is_tolerated_not_fatal() {
    let name = test_name("replay");
    let mut server = spawn_rig(&name);
    let task = tokio::spawn(client_result(name.clone()));
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    handshake(
        &mut server,
        ack_of(ctl::PROTOCOL_VERSION, std::process::id()),
    )
    .await;

    let mut feed = Vec::new();
    for (seq, gen) in [(1u64, 1u64), (1, 1), (2, 1)] {
        let env = env_of(seq, gen, 64);
        ctl::encode_frame(&env, &[0u8; 64], &mut feed)
            .unwrap_or_else(|e| panic!("encode frame seq{seq}: {e:?}"));
    }
    server
        .write_all(&feed)
        .await
        .unwrap_or_else(|e| panic!("feed: {e}"));
    write_msg(
        &mut server,
        &ctl::ControlMessage::Shutdown(ctl::Shutdown {
            reason: ctl::ShutdownReason::Normal,
        }),
    )
    .await;
    let Ok((end, stats)) = bounded_join(task).await else {
        panic!("重放容忍: 客户端任务异常失败")
    };
    assert!(
        matches!(end, ClientEnd::Shutdown),
        "重放后连接必须存活到 SHUTDOWN，实际 {end:?}"
    );
    assert_eq!(stats.delivered_total, 2, "seq 1 与 2 正常投递");
    assert_eq!(stats.invalid_total, 1, "重放 seq 1 记入 invalid");
}
