//! pipe-client — 独立进程 Named Pipe 客户端（M1-T4 §3「真实双进程」入口）。
//!
//! 用法：
//! ```text
//! pipe-client --name <\\.\pipe\x> [--expect-image pipe-server.exe]
//!             [--no-image-check] [--expect-frames N] [--seconds 10] [--hb-ms 1000]
//! ```
//! 连接 → 握手 → 接收循环（全载荷 + 重放锚 + 图案保真校验）；达到
//! `--expect-frames`、deadline 或 SHUTDOWN 后 stdout 输出单行 JSON
//! （含 p50/p95/p99 端到端时延——QPC 同钟差值）；退出码 0=成功。

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use device_bridge::client::{ClientConfig, ClientEnd, PipeClient};
use media_core::prelude::FrameEnvelope;

fn main() {
    match run() {
        Ok(json) => {
            println!("{json}");
        }
        Err(e) => {
            eprintln!("pipe-client: {e}");
            std::process::exit(1);
        }
    }
}

/// 接收过程中的累计（回调写入；主流程读取；std Mutex——回调内无 await）。
#[derive(Default)]
struct Acc {
    delivered: u64,
    invalid: u64,
    corrupt: u64,
    bytes: u64,
    latencies_ns: Vec<u64>,
}

type SharedAcc = Arc<std::sync::Mutex<Acc>>;

/// `parse_args` 的返回（避免类型复杂度告警）。
type ParsedArgs = (String, Option<String>, Option<u64>, u64, u64);

/// 手工参数解析（无 clap——依赖最小化，SBOM 封版前不新增）。
///
/// # Errors
/// 未知参数 / 缺值 / 数值非法。
fn parse_args() -> Result<ParsedArgs, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut name: Option<String> = None;
    let mut image = Some(String::from("pipe-server.exe"));
    let mut expect: Option<u64> = None;
    let mut seconds = 10u64;
    let mut hb_ms = 1000u64;
    let mut i = 0;
    // 取 argv[i+1] 并推进（i 以参数传入，避免闭包长期借用）
    let val = |argv: &[String], i: &mut usize| -> Result<String, String> {
        *i += 1;
        argv.get(*i)
            .cloned()
            .ok_or_else(|| "缺少参数值".to_string())
    };
    while i < argv.len() {
        match argv[i].as_str() {
            "--name" => name = Some(val(&argv, &mut i)?),
            "--expect-image" => image = Some(val(&argv, &mut i)?),
            "--no-image-check" => image = None,
            "--expect-frames" => {
                expect = Some(
                    val(&argv, &mut i)?
                        .parse()
                        .map_err(|_| "--expect-frames 非法")?,
                )
            }
            "--seconds" => seconds = val(&argv, &mut i)?.parse().map_err(|_| "--seconds 非法")?,
            "--hb-ms" => hb_ms = val(&argv, &mut i)?.parse().map_err(|_| "--hb-ms 非法")?,
            other => return Err(format!("未知参数 {other}")),
        }
        i += 1;
    }
    Ok((
        name.ok_or_else(|| "缺少 --name".to_string())?,
        image,
        expect,
        seconds,
        hb_ms,
    ))
}

/// 百分位（ns → ms；取最近序——冒烟/T8 采样窗口内误差远小于阈值）。
fn percentile_ms(v: &[u64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let idx = ((s.len() as f64 * p).floor() as usize).min(s.len() - 1);
    s[idx] as f64 / 1_000_000.0
}

async fn receive() -> Result<String, String> {
    let (name, image, expect, seconds, hb_ms) = parse_args()?;
    let cfg = ClientConfig {
        server_image_hint: image,
        handshake_timeout: Duration::from_secs(5),
        heartbeat_interval: Duration::from_millis(hb_ms.max(50)),
        record_read_timeout: Duration::from_secs(10),
        connect_retries: 200,
        connect_retry_interval: Duration::from_millis(25),
        ..ClientConfig::with_defaults(&name)
    };
    let mut client = PipeClient::new(cfg)?;
    client.connect().await?;

    let acc: SharedAcc = Arc::new(std::sync::Mutex::new(Acc::default()));
    let target_hit = Arc::new(AtomicBool::new(false));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);

    let end_reason = {
        let acc = acc.clone();
        let target_for_callback = target_hit.clone();
        let mut on_frame = move |envelope: &FrameEnvelope, payload: &[u8], arrival_ns: u64| {
            let mut a = acc.lock().unwrap_or_else(|p| p.into_inner());
            a.delivered += 1;
            a.bytes += u64::from(envelope.payload_len);
            if payload.first() != Some(&((envelope.seq & 0xFF) as u8)) {
                a.corrupt += 1;
            }
            a.latencies_ns
                .push(arrival_ns.saturating_sub(envelope.pts_ns));
            if let Some(n) = expect {
                if a.delivered >= n {
                    target_for_callback.store(true, Ordering::SeqCst);
                }
            }
        };
        let mut run_task =
            tokio::spawn(async move { client.run(Some(deadline.into_std()), &mut on_frame).await });
        let mut poll = tokio::time::interval(Duration::from_millis(5));
        loop {
            tokio::select! {
                // JoinHandle: Unpin —— 以 &mut 轮询，保留所有权供 abort/join
                r = &mut run_task => {
                    // JoinHandle 层 + run 层各一个 ?
                    let end = r.map_err(|e| format!("run task: {e}"))??;
                    break match end {
                        ClientEnd::Shutdown => "shutdown".to_string(),
                        ClientEnd::Deadline => "deadline".to_string(),
                        ClientEnd::Disconnected(d) => format!("disconnected:{d}"),
                        ClientEnd::ServerViolation(v) => format!("violation:{v}"),
                        ClientEnd::ServerError(code) => format!("server-error:{code}"),
                    };
                }
                _ = poll.tick() => {
                    if target_hit.load(Ordering::SeqCst) {
                        run_task.abort();
                        // 等待任务完全拆除（future/回调丢弃 → Arc 计数归一）
                        let _ = run_task.await;
                        break "target-reached".to_string();
                    }
                }
            }
        }
    };

    let a = Arc::try_unwrap(acc)
        .map_err(|_| "acc 引用未清空".to_string())?
        .into_inner()
        .unwrap_or_else(|p| p.into_inner());
    if end_reason == "target-reached" && a.corrupt > 0 {
        return Err(format!("传输保真失败：{} 帧图案不符", a.corrupt));
    }
    Ok(format!(
        "{{\"received_total\":{},\"bytes_total\":{},\"invalid_total\":{},\"corrupt_total\":{},\"end_reason\":\"{}\",\"latency_ms_p50\":{:.3},\"latency_ms_p95\":{:.3},\"latency_ms_p99\":{:.3}}}",
        a.delivered,
        a.bytes,
        a.invalid,
        a.corrupt,
        end_reason,
        percentile_ms(&a.latencies_ns, 0.50),
        percentile_ms(&a.latencies_ns, 0.95),
        percentile_ms(&a.latencies_ns, 0.99),
    ))
}

fn run() -> Result<String, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?
        .block_on(receive())
}
