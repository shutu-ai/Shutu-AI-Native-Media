//! §6 场景验证（阈值文档 TH-09/TH-10，docs/tasks/M1_T4_PERF_PLAN.md）：
//! 跨进程断线重连 + 旧代际拒绝（S-RECONNECT）、慢消费者背压（S-BACKPRESSURE）。
//! 非 Mock：真实 pipe-server.exe / pipe-client.exe 三腿重连与限速消费。

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 极简 JSON 数值/字符串字段提取（与 cross_process.rs 同款纪律）。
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

/// 有界等待子进程退出并收集 stdout（超时即 kill）。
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

fn spawn_server(exe: &str, name: &str, extra: &[&str]) -> std::process::Child {
    Command::new(exe)
        .args([
            "--name", name, "--frames", "30", "--fps", "60", "--size", "4096", "--format", "bgra",
            "--width", "4", "--height", "4",
        ])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn pipe-server: {e}"))
}

/// TH-09 S-RECONNECT：gen1（30 帧投递）→ 重连同 gen1（旧代 30 帧全部拒绝）
/// → 重连 gen2（恢复 30 帧投递）。客户端跨腿统计：delivered=60、invalid=30。
#[test]
fn reconnect_rejects_old_generation_frames() {
    let exe = env!("CARGO_BIN_EXE_pipe-server");
    let client_exe = env!("CARGO_BIN_EXE_pipe-client");
    let name = format!(r"\\.\pipe\shutu-t8-reconnect-{}", std::process::id());

    let mut client = Command::new(client_exe)
        .args([
            "--name",
            &name,
            "--expect-image",
            "pipe-server.exe",
            "--seconds",
            "20",
            "--hb-ms",
            "200",
            "--reconnect",
            "2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn pipe-client: {e}"));

    // 腿 1：gen1（客户端等管道出现）
    let mut s1 = spawn_server(exe, &name, &["--generation", "1"]);
    let (s1_code, s1_out) =
        wait_with_timeout(&mut s1, Duration::from_secs(25)).unwrap_or_else(|e| panic!("s1: {e}"));
    assert_eq!(s1_code, 0, "s1 退出码: {s1_out}");
    assert_eq!(
        json_get_u64(&s1_out, "delivered_total"),
        Some(30),
        "s1: {s1_out}"
    );

    // 腿 2：同代 gen1 重发（客户端锚应全拒）
    let mut s2 = spawn_server(exe, &name, &["--generation", "1"]);
    let (s2_code, s2_out) =
        wait_with_timeout(&mut s2, Duration::from_secs(25)).unwrap_or_else(|e| panic!("s2: {e}"));
    assert_eq!(s2_code, 0, "s2 退出码: {s2_out}");
    assert_eq!(
        json_get_u64(&s2_out, "delivered_total"),
        Some(30),
        "s2: {s2_out}"
    );
    assert_eq!(json_get_u64(&s2_out, "generation"), Some(1));

    // 腿 3：gen2 恢复投递
    let mut s3 = spawn_server(exe, &name, &["--generation", "2"]);
    let (s3_code, s3_out) =
        wait_with_timeout(&mut s3, Duration::from_secs(25)).unwrap_or_else(|e| panic!("s3: {e}"));
    assert_eq!(s3_code, 0, "s3 退出码: {s3_out}");
    assert_eq!(
        json_get_u64(&s3_out, "delivered_total"),
        Some(30),
        "s3: {s3_out}"
    );
    assert_eq!(json_get_u64(&s3_out, "generation"), Some(2));

    let (client_code, client_out) = wait_with_timeout(&mut client, Duration::from_secs(30))
        .unwrap_or_else(|e| panic!("client: {e}"));
    eprintln!("client: {client_out}");
    assert_eq!(client_code, 0, "客户端退出码: {client_out}");
    assert_eq!(
        json_get_u64(&client_out, "received_total"),
        Some(60),
        "两代共 60 帧投递: {client_out}"
    );
    assert_eq!(
        json_get_u64(&client_out, "invalid_total"),
        Some(30),
        "旧代 30 帧必须全部拒绝: {client_out}"
    );
    assert_eq!(json_get_u64(&client_out, "corrupt_total"), Some(0));
    assert_eq!(json_get_u64(&client_out, "geo_invalid"), Some(0));
    assert_eq!(json_get_u64(&client_out, "pts_regress"), Some(0));
    assert_eq!(
        json_get_str(&client_out, "end_reason"),
        Some("shutdown"),
        "最终以 SHUTDOWN 收尾: {client_out}"
    );
}

/// TH-10 S-BACKPRESSURE：慢消费者（50ms/帧 ≈ 20fps）对 60fps 生产者——
/// 服务端 DropOldest 必须生效（dropped_total > 0）、两端有界收尾、
/// 客户端零损坏。
#[test]
fn slow_consumer_backpressure_drops_and_stays_bounded() {
    let server_exe = env!("CARGO_BIN_EXE_pipe-server");
    let client_exe = env!("CARGO_BIN_EXE_pipe-client");
    let name = format!(r"\\.\pipe\shutu-t8-backpressure-{}", std::process::id());

    let mut server = Command::new(server_exe)
        .args([
            "--name", &name, "--frames", "120", "--fps", "60", "--size", "262144", "--format",
            "bgra", "--width", "4", "--height", "4",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn pipe-server: {e}"));

    let mut client = Command::new(client_exe)
        .args([
            "--name",
            &name,
            "--expect-image",
            "pipe-server.exe",
            "--seconds",
            "30",
            "--hb-ms",
            "200",
            "--throttle-ms",
            "50",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn pipe-client: {e}"));

    let cap = Duration::from_secs(40);
    let (client_code, client_out) =
        wait_with_timeout(&mut client, cap).unwrap_or_else(|e| panic!("client: {e}"));
    let (server_code, server_out) =
        wait_with_timeout(&mut server, cap).unwrap_or_else(|e| panic!("server: {e}"));

    eprintln!("client: {client_out}");
    eprintln!("server: {server_out}");
    assert_eq!(client_code, 0, "客户端退出码: {client_out}");
    assert_eq!(server_code, 0, "服务端退出码: {server_out}");
    let dropped = json_get_u64(&server_out, "dropped_total");
    assert!(
        dropped.unwrap_or(0) > 0,
        "背压下必须发生 DropOldest: {server_out}"
    );
    assert_eq!(
        json_get_u64(&client_out, "corrupt_total"),
        Some(0),
        "丢弃不得损坏流: {client_out}"
    );
    let received = json_get_u64(&client_out, "received_total").unwrap_or(0);
    assert!(received > 0, "慢消费者必须收到部分帧: {client_out}");
    assert!(
        received < 120,
        "慢消费者在服务端关停前不应追平生产者: received={received}"
    );
}
