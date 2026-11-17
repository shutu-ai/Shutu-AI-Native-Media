//! gst-pipe-server ↔ pipe-client 端到端冒烟（M1-T6）。
//!
//! 真实 GStreamer 管线（videotestsrc→appsink 帧汇）→ Named Pipe → 客户端
//! 全载荷接收 + 几何/PTS 核验。CI 证据边界：双进程用户级通道验证，
//! **非 OS 虚拟摄像头验证**（AGENTS §4——OS 级由 M1-T6 真机 run 覆盖）。
//!
//! 运行前置：PATH 含 GStreamer MSVC bin（scripts/ci.ps1 已设置）。

use std::process::{Command, Stdio};
use std::time::Duration;

/// 320x240@30 × 30 帧：小帧快速（~1s 推送窗），geometry 走 NV12 紧凑布局。
#[test]
fn gst_producer_delivers_nv12_frames_to_client() {
    let pipe = format!("shutu-ci-gst-e2e-{}", std::process::id());
    let fps = "30";
    let frames = "30";

    let server = Command::new(env!("CARGO_BIN_EXE_gst-pipe-server"))
        .args([
            "--name", &pipe, "--frames", frames, "--width", "320", "--height", "240", "--fps", fps,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn gst-pipe-server: {e}"));

    // 服务端首会话等待窗 10s；此处 ~300ms 后启动客户端足够
    std::thread::sleep(Duration::from_millis(300));

    let client_out = Command::new(env!("CARGO_BIN_EXE_pipe-client"))
        .args([
            "--name",
            &pipe,
            "--expect-frames",
            frames,
            "--no-pattern-check", // 真实帧源无 (seq&0xFF) 字节图案
            "--expect-format",
            "nv12",
            "--expect-width",
            "320",
            "--expect-height",
            "240",
            "--expect-image",
            "gst-pipe-server.exe",
            "--seconds",
            "25",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap_or_else(|e| panic!("spawn pipe-client: {e}"));

    let server_out = server
        .wait_with_output()
        .unwrap_or_else(|e| panic!("wait gst-pipe-server: {e}"));

    let client_stdout = String::from_utf8_lossy(&client_out.stdout).to_string();
    let server_stdout = String::from_utf8_lossy(&server_out.stdout).to_string();
    let server_stderr = String::from_utf8_lossy(&server_out.stderr).to_string();

    assert!(
        client_out.status.success(),
        "pipe-client failed rc={:?}: {client_stdout} {}",
        client_out.status.code(),
        String::from_utf8_lossy(&client_out.stderr)
    );
    assert!(
        server_out.status.success(),
        "gst-pipe-server failed rc={:?}: {server_stderr}",
        server_out.status.code()
    );
    // 客户端：30 帧全收、几何/PTS 零违例、target-reached
    assert!(
        client_stdout.contains("\"received_total\":30"),
        "client JSON wrong: {client_stdout}"
    );
    assert!(
        client_stdout.contains("\"corrupt_total\":0"),
        "corruption flagged: {client_stdout}"
    );
    assert!(
        client_stdout.contains("\"geo_invalid\":0"),
        "geometry violations: {client_stdout}"
    );
    assert!(
        client_stdout.contains("\"pts_regress\":0"),
        "pts regressions: {client_stdout}"
    );
    assert!(
        client_stdout.contains("\"end_reason\":\"target-reached\""),
        "end reason wrong: {client_stdout}"
    );
    // 服务端：30 帧全部送达 + 真实 GStreamer 帧计数一致（pushed == gst frames）
    assert!(
        server_stdout.contains("\"delivered_total\":30"),
        "server JSON wrong: {server_stdout}"
    );
    assert!(
        server_stdout.contains("\"gst_frames_received\":30"),
        "gst frame count wrong: {server_stdout}"
    );
    assert!(
        server_stdout.contains("\"pushed_total\":30"),
        "pushed count wrong: {server_stdout}"
    );
}
