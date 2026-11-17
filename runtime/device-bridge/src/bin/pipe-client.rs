//! pipe-client — 独立进程 Named Pipe 客户端（M1-T4 §3「真实双进程」入口）。
//!
//! 用法：
//! ```text
//! pipe-client --name <\\.\pipe\x> [--expect-image pipe-server.exe]
//!             [--no-image-check] [--no-pattern-check] [--expect-frames N] [--seconds 10] [--hb-ms 1000]
//!             [--skip-first N] [--throttle-ms MS] [--reconnect N]
//!             [--expect-format nv12|bgra --expect-width W --expect-height H]
//! ```
//! 连接 → 握手 → 接收循环（**全载荷逐字节**保真 + 重放锚 + 几何核验 +
//! pts 单调核验）；达到 `--expect-frames`、deadline 或 SHUTDOWN 后输出单行
//! JSON（p50/p95/p99 端到端时延——QPC 同钟差值 + T8 采样窗口指标）；退出码 0=成功。
//! `--reconnect N`：SHUTDOWN/断开后重连最多 N 次（统计跨腿累计——S-RECONNECT 场景）。

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use device_bridge::client::{ClientConfig, ClientEnd, PipeClient};
use device_bridge::stages::{
    chronological_quarter_p50_ms, percentile_ms, SharedStageSamples, StageSamples,
};
use media_core::prelude::{EnvelopePixelFormat, FrameEnvelope};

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
    corrupt: u64,
    bytes: u64,
    latencies_ns: Vec<u64>,
    /// 几何核验违例（PixelFormat/stride/offset 与期望不符）。
    geo_invalid: u64,
    /// pts 回退次数（单调性违例）。
    pts_regress: u64,
    last_pts: u64,
    /// 采样窗口（skip-first 之后）：帧数 / 字节 / 首末到达差（ns）。
    window_frames: u64,
    window_bytes: u64,
    window_first_arrival_ns: u64,
    window_last_arrival_ns: u64,
    /// 段5 图案校验样本（ns；PERF_PLAN v1.1 §4.4，仅记录——测试侧成本）。
    verify_ns: Vec<u64>,
}

type SharedAcc = Arc<std::sync::Mutex<Acc>>;

/// CLI 期望几何（提供即逐帧核验 PixelFormat/stride/offset）。
#[derive(Clone, Copy)]
struct ExpectGeometry {
    nv12: bool,
    width: u16,
    height: u16,
}

struct Args {
    name: String,
    image: Option<String>,
    expect_frames: Option<u64>,
    seconds: u64,
    hb_ms: u64,
    skip_first: u64,
    throttle_ms: u64,
    reconnect: u64,
    no_pattern_check: bool,
    geometry: Option<ExpectGeometry>,
}

/// 手工参数解析（无 clap——依赖最小化，SBOM 封版前不新增）。
///
/// # Errors
/// 未知参数 / 缺值 / 数值非法。
fn parse_args() -> Result<Args, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut name: Option<String> = None;
    let mut image = Some(String::from("pipe-server.exe"));
    let mut expect_frames: Option<u64> = None;
    let mut seconds = 10u64;
    let mut hb_ms = 1000u64;
    let mut skip_first = 0u64;
    let mut throttle_ms = 0u64;
    let mut reconnect = 0u64;
    let mut no_pattern_check = false;
    let mut geometry: Option<ExpectGeometry> = None;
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
            // M1-T6：真实帧源（gst-pipe-server SMPTE 图案）无 (seq&0xFF) 字节图案——
            // 关闭字节级保真断言；几何核验（TH-03）与 pts 单调（TH-04）仍然生效。
            "--no-pattern-check" => no_pattern_check = true,
            "--expect-frames" => {
                expect_frames = Some(
                    val(&argv, &mut i)?
                        .parse()
                        .map_err(|_| "--expect-frames 非法")?,
                )
            }
            "--seconds" => seconds = val(&argv, &mut i)?.parse().map_err(|_| "--seconds 非法")?,
            "--hb-ms" => hb_ms = val(&argv, &mut i)?.parse().map_err(|_| "--hb-ms 非法")?,
            "--skip-first" => {
                skip_first = val(&argv, &mut i)?
                    .parse()
                    .map_err(|_| "--skip-first 非法")?
            }
            "--throttle-ms" => {
                throttle_ms = val(&argv, &mut i)?
                    .parse()
                    .map_err(|_| "--throttle-ms 非法")?
            }
            "--reconnect" => {
                reconnect = val(&argv, &mut i)?
                    .parse()
                    .map_err(|_| "--reconnect 非法")?
            }
            "--expect-format" => {
                let nv12 = match val(&argv, &mut i)?.as_str() {
                    "nv12" => true,
                    "bgra" => false,
                    other => return Err(format!("--expect-format 不支持 {other}")),
                };
                let g = geometry.get_or_insert(ExpectGeometry {
                    nv12,
                    width: 0,
                    height: 0,
                });
                g.nv12 = nv12;
            }
            "--expect-width" => {
                let w: u16 = val(&argv, &mut i)?
                    .parse()
                    .map_err(|_| "--expect-width 非法")?;
                let g = geometry.get_or_insert(ExpectGeometry {
                    nv12: false,
                    width: 0,
                    height: 0,
                });
                g.width = w;
            }
            "--expect-height" => {
                let h: u16 = val(&argv, &mut i)?
                    .parse()
                    .map_err(|_| "--expect-height 非法")?;
                let g = geometry.get_or_insert(ExpectGeometry {
                    nv12: false,
                    width: 0,
                    height: 0,
                });
                g.height = h;
            }
            other => return Err(format!("未知参数 {other}")),
        }
        i += 1;
    }
    if let Some(g) = geometry {
        if g.width == 0 || g.height == 0 {
            return Err("--expect-format 需要同时提供 --expect-width/--expect-height".into());
        }
    }
    Ok(Args {
        // 管道名归一化（补 `\\.\pipe\` 前缀 / 修复 shell 反斜杠折叠）
        name: device_bridge::client::full_pipe_name(name.ok_or_else(|| "缺少 --name".to_string())?),
        image,
        expect_frames,
        seconds,
        hb_ms,
        skip_first,
        throttle_ms,
        reconnect,
        no_pattern_check,
        geometry,
    })
}

/// 几何逐帧核验（TH-03）：PixelFormat + stride/offset 与期望一致。
fn geometry_ok(g: &ExpectGeometry, env: &FrameEnvelope) -> bool {
    let w = u32::from(g.width);
    let h = u32::from(g.height);
    let format_ok = if g.nv12 {
        env.format == EnvelopePixelFormat::Nv12
    } else {
        env.format == EnvelopePixelFormat::Bgra
    };
    let stride_ok = if g.nv12 {
        env.planes[0].stride == w
            && env.planes[0].offset == 0
            && env.planes[1].stride == w
            && env.planes[1].offset == w * h
            && env.planes[2].stride == 0
            && env.planes[3].stride == 0
    } else {
        env.planes[0].stride == w * 4
            && env.planes[0].offset == 0
            && env.planes[1].stride == 0
            && env.planes[2].stride == 0
            && env.planes[3].stride == 0
    };
    format_ok && stride_ok && env.width == g.width && env.height == g.height
}

async fn receive() -> Result<String, String> {
    let args = parse_args()?;
    let cfg = ClientConfig {
        server_image_hint: args.image.clone(),
        handshake_timeout: Duration::from_secs(5),
        heartbeat_interval: Duration::from_millis(args.hb_ms.max(50)),
        record_read_timeout: Duration::from_secs(10),
        connect_retries: 200,
        connect_retry_interval: Duration::from_millis(25),
        ..ClientConfig::with_defaults(&args.name)
    };
    let mut client = PipeClient::new(cfg)?;
    client.connect().await?;
    // 分段计时句柄（连接后即刻克隆——abort 收回路径样本不丢失）
    let stage: SharedStageSamples = client.stage_handle();

    let acc: SharedAcc = Arc::new(std::sync::Mutex::new(Acc::default()));
    let target_hit = Arc::new(AtomicBool::new(false));

    // CPU 采样基线（含连接；含全载荷逐字节校验成本——如实记录）
    let cpu_start =
        device_bridge::ffi::current_process_cpu_times().map_err(|e| format!("cpu_times: {e}"))?;

    let expected_geometry = args.geometry;
    let no_pattern_check = args.no_pattern_check;
    let skip_first = args.skip_first;
    let throttle = Duration::from_millis(args.throttle_ms);
    let expect_frames = args.expect_frames;

    let mut end_reason;
    // 重放拒绝计数取自库层 ClientStats（回调只对通过锚的帧触发）；
    // 每次收回 client 时快照。abort（target-reached）路径 client 已丢弃，
    // 保留上一快照——该路径仅在 delivered 达标后触发，达标前若有拒绝帧
    // 则 delivered 无法达标、不会 abort，故不会漏计计划场景中的拒绝数。
    let mut invalid_snapshot = 0u64;
    let mut legs_left = args.reconnect;
    let mut client_back: Option<PipeClient> = None;
    loop {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(args.seconds);
        target_hit.store(false, Ordering::SeqCst);
        {
            let acc = acc.clone();
            let target_for_callback = target_hit.clone();
            let mut on_frame = move |envelope: &FrameEnvelope, payload: &[u8], arrival_ns: u64| {
                let mut a = acc.lock().unwrap_or_else(|p| p.into_inner());
                a.delivered += 1;
                a.bytes += u64::from(envelope.payload_len);
                // 全载荷逐字节保真（TH-01）：图案 = (seq & 0xFF) 重复
                // 段5 校验成本计时（PERF_PLAN v1.1 §4.4；仅记录）
                let expected = (envelope.seq & 0xFF) as u8;
                let t_v0 = device_bridge::ffi::qpc_now_ns().unwrap_or(0);
                let corrupt = if no_pattern_check {
                    false
                } else {
                    payload.iter().any(|&b| b != expected)
                };
                let t_v1 = device_bridge::ffi::qpc_now_ns().unwrap_or(0);
                a.verify_ns.push(t_v1.saturating_sub(t_v0));
                if corrupt {
                    a.corrupt += 1;
                }
                // 几何核验（TH-03）
                if let Some(g) = expected_geometry {
                    if !geometry_ok(&g, envelope) {
                        a.geo_invalid += 1;
                    }
                }
                // pts 单调（TH-04）
                if envelope.pts_ns < a.last_pts {
                    a.pts_regress += 1;
                }
                a.last_pts = envelope.pts_ns;
                // 采样窗口（skip-first 之后的帧计入；到达序 = 计入序）
                if a.delivered > skip_first {
                    if a.window_frames == 0 {
                        a.window_first_arrival_ns = arrival_ns;
                    }
                    a.window_frames += 1;
                    a.window_bytes += u64::from(envelope.payload_len);
                    a.window_last_arrival_ns = arrival_ns;
                    let lat = arrival_ns.saturating_sub(envelope.pts_ns);
                    a.latencies_ns.push(lat);
                }
                if let Some(n) = expect_frames {
                    if a.delivered >= n {
                        target_for_callback.store(true, Ordering::SeqCst);
                    }
                }
                if !throttle.is_zero() {
                    std::thread::sleep(throttle);
                }
            };
            let mut run_task = tokio::spawn(async move {
                let end = client.run(Some(deadline.into_std()), &mut on_frame).await;
                (end, client) // 收回 client 所有权供重连
            });
            let mut poll = tokio::time::interval(Duration::from_millis(5));
            let leg_end = loop {
                tokio::select! {
                    // JoinHandle: Unpin —— 以 &mut 轮询，保留所有权供 abort/join
                    r = &mut run_task => {
                        // JoinHandle 层一个 ?；(end, client) 解构后 run 层一个 ?
                        let (end, reclaimed) = r.map_err(|e| format!("run task: {e}"))?;
                        let (end, reclaimed) = (end?, reclaimed);
                        client_back = Some(reclaimed);
                        break end;
                    }
                    _ = poll.tick() => {
                        if target_hit.load(Ordering::SeqCst) {
                            run_task.abort();
                            // 等待任务完全拆除（future/回调丢弃 → Arc 计数归一）
                            let _ = run_task.await;
                            break ClientEnd::Disconnected("target-reached".into());
                        }
                    }
                }
            };
            end_reason = match leg_end {
                ClientEnd::Shutdown => "shutdown".to_string(),
                ClientEnd::Deadline => "deadline".to_string(),
                ClientEnd::Disconnected(d) => {
                    if d == "target-reached" {
                        "target-reached".to_string()
                    } else {
                        format!("disconnected:{d}")
                    }
                }
                ClientEnd::ServerViolation(v) => format!("violation:{v}"),
                ClientEnd::ServerError(code) => format!("server-error:{code}"),
            };
        }
        // 重连判定（S-RECONNECT 场景）：SHUTDOWN/正常断开且预算未用尽
        let reconnectable = end_reason == "shutdown" || end_reason.starts_with("disconnected:");
        // client 所有权回收：abort（target-reached）路径丢失 client——
        // 该路径与重连互斥；无后续腿时直接收尾
        match client_back.take() {
            Some(c) => {
                invalid_snapshot = c.stats().invalid_total;
                client = c;
            }
            None if reconnectable && legs_left > 0 => {
                return Err("abort 丢失 client 但仍有重连预算（expect 与 reconnect 互斥）".into());
            }
            None => break,
        }
        if reconnectable && legs_left > 0 {
            legs_left -= 1;
            client.reconnect().await?;
            continue;
        }
        break;
    }

    let cpu_end =
        device_bridge::ffi::current_process_cpu_times().map_err(|e| format!("cpu_times: {e}"))?;
    let cpu_user_ms = (cpu_end.user_100ns.saturating_sub(cpu_start.user_100ns)) as f64 / 10_000.0;
    let cpu_kernel_ms =
        (cpu_end.kernel_100ns.saturating_sub(cpu_start.kernel_100ns)) as f64 / 10_000.0;
    let mem = device_bridge::ffi::current_process_memory().map_err(|e| format!("memory: {e}"))?;
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);

    let a = Arc::try_unwrap(acc)
        .map_err(|_| "acc 引用未清空".to_string())?
        .into_inner()
        .unwrap_or_else(|p| p.into_inner());
    if end_reason == "target-reached" && a.corrupt > 0 {
        return Err(format!("传输保真失败：{} 帧图案不符", a.corrupt));
    }
    let window_ms = if a.window_frames > 1 {
        (a.window_last_arrival_ns - a.window_first_arrival_ns) as f64 / 1_000_000.0
    } else {
        0.0
    };
    let throughput_mb_s = if window_ms > 0.0 {
        a.window_bytes as f64 / 1_048_576.0 / (window_ms / 1000.0)
    } else {
        0.0
    };
    let consumer_fps = if window_ms > 0.0 {
        (a.window_frames - 1) as f64 / (window_ms / 1000.0)
    } else {
        0.0
    };
    // 分段计时汇总（PERF_PLAN v1.1 §4.4；样本仅对投递帧记录）
    let (read_p, decode_p, cb_p, stage_n) = StageSamples::with_lock(&stage, |s| {
        (
            s.read_io_percentiles_ms(),
            s.decode_percentiles_ms(),
            s.callback_percentiles_ms(),
            s.sample_count(),
        )
    });
    let quarters = chronological_quarter_p50_ms(&a.latencies_ns);
    Ok(format!(
        "{{\"received_total\":{},\"bytes_total\":{},\"invalid_total\":{},\"corrupt_total\":{},\"geo_invalid\":{},\"pts_regress\":{},\"end_reason\":\"{}\",\"latency_ms_p50\":{:.3},\"latency_ms_p95\":{:.3},\"latency_ms_p99\":{:.3},\"latency_ms_p50_q1\":{:.3},\"latency_ms_p50_q4\":{:.3},\"window_frames\":{},\"window_ms\":{:.1},\"throughput_mb_s\":{:.2},\"consumer_fps\":{:.2},\"cpu_user_ms\":{:.1},\"cpu_kernel_ms\":{:.1},\"peak_working_set_mb\":{:.1},\"peak_private_mb\":{:.1},\"stage_samples\":{},\"stage_read_ms_p50\":{:.3},\"stage_read_ms_p95\":{:.3},\"stage_read_ms_p99\":{:.3},\"stage_decode_ms_p50\":{:.3},\"stage_decode_ms_p95\":{:.3},\"stage_decode_ms_p99\":{:.3},\"stage_cb_ms_p50\":{:.3},\"stage_cb_ms_p95\":{:.3},\"stage_cb_ms_p99\":{:.3},\"verify_ms_p50\":{:.3},\"verify_ms_p95\":{:.3}}}",
        a.delivered,
        a.bytes,
        invalid_snapshot,
        a.corrupt,
        a.geo_invalid,
        a.pts_regress,
        end_reason,
        percentile_ms(&a.latencies_ns, 0.50),
        percentile_ms(&a.latencies_ns, 0.95),
        percentile_ms(&a.latencies_ns, 0.99),
        quarters[0],
        quarters[3],
        a.window_frames,
        window_ms,
        throughput_mb_s,
        consumer_fps,
        cpu_user_ms,
        cpu_kernel_ms,
        mb(mem.peak_working_set),
        mb(mem.peak_private_bytes),
        stage_n,
        read_p.0,
        read_p.1,
        read_p.2,
        decode_p.0,
        decode_p.1,
        decode_p.2,
        cb_p.0,
        cb_p.1,
        cb_p.2,
        percentile_ms(&a.verify_ns, 0.50),
        percentile_ms(&a.verify_ns, 0.95),
    ))
}

fn run() -> Result<String, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?
        .block_on(receive())
}
