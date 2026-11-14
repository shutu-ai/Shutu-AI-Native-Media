//! 跨进程冒烟（M1-T4 §3 核心验收）：两个**独立 OS 进程**（pipe-server.exe /
//! pipe-client.exe）通过 Named Pipe 传输 FrameEnvelope + 完整 payload。
//!
//! Mock/进程内测试不构成 OS 级证据——本测试是「设备被消费」语义的进程级
//! 最小闭环（完整真机证据链在 T8 性能与 T7 安全测试中补齐）。

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 极简 JSON 数值/字符串字段提取（无 serde——与 bin 同一依赖纪律）。
fn json_get_u64(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\":");
    let start = json.find(&pat)? + pat.len();
    let rest = &json[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn json_get_str<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\":\"");
    let start = json.find(&pat)? + pat.len();
    let rest = &json[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// 有界等待子进程退出并收集 stdout（防挂死——P1-2 纪律同样约束测试）。
fn wait_with_timeout(
    child: &mut std::process::Child,
    cap: Duration,
) -> Result<(i32, String), String> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = child
                    .stdout
                    .take()
                    .map(|mut s| {
                        use std::io::Read;
                        let mut buf = String::new();
                        let _ = s.read_to_string(&mut buf);
                        buf
                    })
                    .unwrap_or_default();
                return Ok((status.code().unwrap_or(-1), out));
            }
            Ok(None) => {
                if start.elapsed() > cap {
                    let _ = child.kill();
                    return Err(format!("子进程超 {}s 未退出", cap.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("try_wait: {e}")),
        }
    }
}

#[test]
fn cross_process_server_client_smoke() {
    let name = format!(r"\\.\pipe\shutu-t5-xproc-{}", std::process::id());

    let mut server = Command::new(env!("CARGO_BIN_EXE_pipe-server"))
        .args([
            "--name", &name, "--frames", "30", "--fps", "60", "--size", "4096", "--format", "bgra",
            "--width", "4", "--height", "4",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn pipe-server: {e}"));

    let mut client = Command::new(env!("CARGO_BIN_EXE_pipe-client"))
        .args([
            "--name",
            &name,
            "--expect-image",
            "pipe-server.exe",
            "--expect-frames",
            "30",
            "--seconds",
            "20",
            "--hb-ms",
            "200",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn pipe-client: {e}"));

    let cap = Duration::from_secs(25);
    let (client_code, client_out) =
        wait_with_timeout(&mut client, cap).unwrap_or_else(|e| panic!("client: {e}"));
    let (server_code, server_out) =
        wait_with_timeout(&mut server, cap).unwrap_or_else(|e| panic!("server: {e}"));

    eprintln!("client: {client_out}");
    eprintln!("server: {server_out}");

    assert_eq!(client_code, 0, "客户端退出码（stdout: {client_out}）");
    assert_eq!(server_code, 0, "服务端退出码（stdout: {server_out}）");

    // 客户端：30 帧全收、零重放、零损坏、端到端时延为正且有界
    assert_eq!(
        json_get_u64(&client_out, "received_total"),
        Some(30),
        "跨进程收帧数（stdout: {client_out}）"
    );
    assert_eq!(json_get_u64(&client_out, "invalid_total"), Some(0));
    assert_eq!(json_get_u64(&client_out, "corrupt_total"), Some(0));
    assert_eq!(
        json_get_str(&client_out, "end_reason"),
        Some("target-reached"),
        "应以达到目标帧数收尾（stdout: {client_out}）"
    );
    // p50 是小数字符串（如 "0.123"）——json_get_u64 截断整数部分，这里按 f64 解析
    let p50_ms: f64 = client_out
        .split("\"latency_ms_p50\":")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(f64::MAX);
    assert!(p50_ms < 1000.0, "端到端 p50 时延异常: {p50_ms}ms");

    // 服务端：30 帧全投递、单会话、无拒绝
    assert_eq!(
        json_get_u64(&server_out, "delivered_total"),
        Some(30),
        "服务端投递数（stdout: {server_out}）"
    );
    assert_eq!(json_get_u64(&server_out, "sessions_total"), Some(1));
    assert_eq!(json_get_u64(&server_out, "rejected_total"), Some(0));
    assert_eq!(json_get_u64(&server_out, "active_sessions"), Some(0));
}
