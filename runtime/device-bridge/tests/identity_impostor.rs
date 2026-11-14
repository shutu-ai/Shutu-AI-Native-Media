//! §4-5 跨进程伪造服务端负向测试：改名的**真实** pipe-server.exe 以不同
//! 映像名监听，客户端（--expect-image pipe-server.exe）必须拒绝——身份
//! 核验在真实 OS 进程边界上生效（非 Mock： impostor 是完整功能的服务端，
//! 仅映像名不符）。

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 有界等待子进程退出（超时即 kill——P1-2 纪律同样约束测试）。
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

fn collect_stderr(child: &mut std::process::Child) -> String {
    child
        .stderr
        .take()
        .map(|mut s| {
            use std::io::Read;
            let mut buf = String::new();
            let _ = s.read_to_string(&mut buf);
            buf
        })
        .unwrap_or_default()
}

#[test]
fn client_rejects_impostor_server_image() {
    let name = format!(r"\\.\pipe\shutu-t7-impostor-{}", std::process::id());
    let real_server = env!("CARGO_BIN_EXE_pipe-server");

    // 伪造者：完整功能服务端，仅映像名不同
    let impostor_path: PathBuf =
        std::env::temp_dir().join(format!("shutu-t7-impostor-{}.exe", std::process::id()));
    std::fs::copy(real_server, &impostor_path).unwrap_or_else(|e| panic!("copy impostor: {e}"));

    let mut impostor = Command::new(&impostor_path)
        .args([
            "--name", &name, "--frames", "5", "--fps", "30", "--size", "1024", "--format", "bgra",
            "--width", "4", "--height", "4",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn impostor: {e}"));

    let mut client = Command::new(env!("CARGO_BIN_EXE_pipe-client"))
        .args([
            "--name",
            &name,
            "--expect-image",
            "pipe-server.exe",
            "--expect-frames",
            "5",
            "--seconds",
            "15",
            "--hb-ms",
            "200",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn pipe-client: {e}"));

    let cap = Duration::from_secs(30);
    let client_res = wait_with_timeout(&mut client, cap);
    let impostor_res = wait_with_timeout(&mut impostor, cap);

    // 清理：伪造者二进制（进程结束后才可删除）
    let _ = std::fs::remove_file(&impostor_path);

    let (client_code, _client_out) = client_res.unwrap_or_else(|e| panic!("client: {e}"));
    let client_err = collect_stderr(&mut client);
    assert_ne!(
        client_code, 0,
        "映像不符的伪造服务端必须被拒绝（退出码非 0）"
    );
    let evidence = format!("{_client_out}{client_err}");
    assert!(
        evidence.to_lowercase().contains("image") || evidence.to_lowercase().contains("映像"),
        "拒绝证据必须指向映像核验: {evidence}"
    );
    // 伪造者自身按有界流程收尾（推帧/排空超时/关停），不得挂死
    let (imp_code, _imp_out) = impostor_res.unwrap_or_else(|e| panic!("impostor: {e}"));
    let _ = imp_code;
}
