//! gst-pipe-server — 真实 GStreamer 管线帧源 → Named Pipe（M1-T6，goal §2）。
//!
//! 链路（用户批准的最小 FrameSink 扩展，gst-adapter 仍是唯一 GStreamer 平面）：
//! `videotestsrc(smpte,is-live) → videoconvert → capsfilter(NV12 WxH@fps)`
//! `→ queue(leaky=downstream) → appsink → [SinkFrame] → FrameEnvelope → 服务器有界队列`
//!
//! 与 pipe-server（M1-T4 合成字节图案）的区别：帧数据来自真实 GStreamer
//! 映射缓冲——端到端验收（AGENTS §4）不得以合成字节帧替代本入口。
//!
//! 用法：
//! ```text
//! gst-pipe-server --name <\\.\pipe\x> [--width 1280 --height 720 --fps 30]
//!                 [--frames N]  （0 = 无限运行，Ctrl-C 优雅收尾；taskkill = 硬杀，故障注入用）
//!                 [--sddl <SDDL>]（缺省 = 属主 GRGW——负向 fail-closed 实测用；
//!                                  真机部署必须显式授 LocalService，见 ADR-012 S2）
//!                 [--generation 1]
//! ```
//! 优雅收尾输出单行 JSON 指标；硬杀无输出（故障注入预期）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use device_bridge::control as ctl;
use device_bridge::ffi;
use device_bridge::server::{spawn_server, ServerConfig};
use gst_adapter::{FrameSink, PipelineConfig, TestVideoPipeline};
use media_core::policy::{FramePolicy, PixelFormat};
use media_core::prelude::{EnvelopePixelFormat, FrameEnvelope, PlaneLayout};

struct Args {
    name: String,
    frames: u64,
    fps: u32,
    width: u16,
    height: u16,
    sddl: Option<String>,
    generation: u64,
}

/// 手工参数解析（无 clap——依赖最小化，SBOM 封版前不新增）。
///
/// # Errors
/// 未知参数 / 缺值 / 数值非法。
fn parse_args() -> Result<Args, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut name: Option<String> = None;
    let mut frames = 0u64;
    let mut fps = 30u32;
    let mut width = 1280u16;
    let mut height = 720u16;
    let mut sddl: Option<String> = None;
    let mut generation = 1u64;
    let mut i = 0;
    let val = |argv: &[String], i: &mut usize| -> Result<String, String> {
        *i += 1;
        argv.get(*i)
            .cloned()
            .ok_or_else(|| "缺少参数值".to_string())
    };
    while i < argv.len() {
        match argv[i].as_str() {
            "--name" => name = Some(val(&argv, &mut i)?),
            "--frames" => frames = val(&argv, &mut i)?.parse().map_err(|_| "--frames 非法")?,
            "--fps" => fps = val(&argv, &mut i)?.parse().map_err(|_| "--fps 非法")?,
            "--width" => width = val(&argv, &mut i)?.parse().map_err(|_| "--width 非法")?,
            "--height" => height = val(&argv, &mut i)?.parse().map_err(|_| "--height 非法")?,
            "--sddl" => sddl = Some(val(&argv, &mut i)?),
            "--generation" => {
                generation = val(&argv, &mut i)?
                    .parse()
                    .map_err(|_| "--generation 非法")?
            }
            other => return Err(format!("未知参数 {other}")),
        }
        i += 1;
    }
    Ok(Args {
        name: device_bridge::client::full_pipe_name(name.ok_or_else(|| "缺少 --name".to_string())?),
        frames,
        fps,
        width,
        height,
        sddl,
        generation,
    })
}

/// 帧计数/背压累计（appsink 线程写入；主流程收尾读取；std Mutex 无 await）。
#[derive(Default)]
struct ProducerAcc {
    pushed: u64,
    push_errors: u64,
    /// DropOldest 逐出累计（下游背压可观测）。
    evicted: u64,
    /// (qpc_ns 打点, 缓冲 pts_ns, map_size) —— 时延分解与几何核验用。
    samples: Vec<(u64, u64, u64)>,
}

async fn serve(args: Args) -> Result<String, String> {
    let sddl = match args.sddl.clone() {
        Some(s) => Some(s),
        None => {
            // 缺省 DACL：本进程用户 GRGW（**负向实测入口**——Frame Server 跨身份
            // 连接将 err=5 fail-closed；真机部署必须显式 --sddl 授 LocalService）
            let sid = ffi::process_sid_string(std::process::id())
                .map_err(|e| format!("SID 查询失败: {e}"))?;
            Some(format!("D:P(A;;GRGW;;;{sid})"))
        }
    };
    let cfg = ServerConfig {
        sddl,
        ..ServerConfig::with_defaults(&args.name)
    };
    let (handle, join) = spawn_server(cfg)?;

    handle.set_format(ctl::FormatAnnounce {
        format: EnvelopePixelFormat::Nv12,
        width: args.width,
        height: args.height,
        fps_milli: args.fps * 1000,
        graph_version: args.generation,
        max_frame_bytes: ctl::limit::MAX_FRAME_PAYLOAD,
    });

    let acc = Arc::new(Mutex::new(ProducerAcc::default()));
    let seq = Arc::new(AtomicU64::new(0));
    let duration_ns = 1_000_000_000u64 / u64::from(args.fps.max(1));
    let (w, h) = (u32::from(args.width), u32::from(args.height));
    let generation = args.generation;

    let h_cb = handle.clone();
    let acc_cb = Arc::clone(&acc);
    let seq_cb = Arc::clone(&seq);
    let sink: FrameSink = Arc::new(move |f: &gst_adapter::SinkFrame<'_>| {
        let s = seq_cb.fetch_add(1, Ordering::Relaxed) + 1;
        let pts = ffi::qpc_now_ns().unwrap_or(0);
        let env = FrameEnvelope {
            seq: s,
            generation,
            pts_ns: pts,
            duration_ns,
            graph_version: generation,
            format: EnvelopePixelFormat::Nv12,
            width: u16::try_from(f.width).unwrap_or(0),
            height: u16::try_from(f.height).unwrap_or(0),
            planes: [
                PlaneLayout {
                    stride: f.width,
                    offset: 0,
                },
                PlaneLayout {
                    stride: f.width,
                    offset: f.width * f.height,
                },
                PlaneLayout::ZERO,
                PlaneLayout::ZERO,
            ],
            payload_len: f.data.len() as u32,
        };
        match h_cb.push_frame(&env, f.data) {
            Ok(outcome) => {
                if let Ok(mut a) = acc_cb.lock() {
                    a.pushed += 1;
                    a.evicted += outcome.evicted;
                    if a.samples.len() < 200_000 {
                        a.samples.push((pts, f.pts_ns, f.map_size));
                    }
                }
            }
            Err(_) => {
                // 有界策略（RejectNew 等）：计数丢帧，不崩溃——消费侧起停/背压
                // 不得击穿生产者（基线 §3.4）。
                if let Ok(mut a) = acc_cb.lock() {
                    a.push_errors += 1;
                }
            }
        }
    });

    let policy = FramePolicy {
        width: w,
        height: h,
        fps: args.fps,
        format: PixelFormat::Nv12,
    };
    let pconf = PipelineConfig {
        policy,
        ..PipelineConfig::default_720p30()
    };
    let pipeline = TestVideoPipeline::build_with_frame_sink(pconf, Some(sink))
        .map_err(|e| format!("pipeline: {e}"))?;

    // 等待会话建立（有界 10s）——与 pipe-server 相同语义。
    // 等「注册」（registered_sessions，握手完成并挂上扇出队列）而非
    // accept 计数：多会话语义下注册前的 push 按实时丢弃，不等注册会
    // 白丢开头若干帧（M1-T6 KI-G0-2）。
    let session_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while handle.registered_sessions() == 0 {
        if tokio::time::Instant::now() >= session_deadline {
            return Err("等待会话超时（10s）".to_string());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let cpu_start = ffi::current_process_cpu_times().map_err(|e| format!("cpu_times: {e}"))?;
    pipeline
        .start()
        .map_err(|e| format!("pipeline start: {e}"))?;

    if args.frames > 0 {
        // 定量模式：推满 --frames 帧后优雅收尾（等待上限留足 2× 名义时长 + 10s）
        let limit = Duration::from_secs(2 * args.frames / u64::from(args.fps.max(1)) + 10);
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let done = acc.lock().map(|a| a.pushed >= args.frames).unwrap_or(false);
            if done || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    } else {
        // 无限模式：Ctrl-C 优雅收尾（taskkill //F = 硬杀，无 JSON——故障注入预期）
        let _ = tokio::signal::ctrl_c().await;
    }

    pipeline.stop().map_err(|e| format!("pipeline stop: {e}"))?;
    // 排空队列再 SHUTDOWN（有界 2s）
    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().active_sessions != 0 && tokio::time::Instant::now() < drain_deadline {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    // accept 循环的最终结果必须显形（真机 2026-11-24：监听死亡曾被 let _ 吞掉）
    let accept_result: Result<(), String> = join
        .await
        .map_err(|e| format!("accept join: {e}"))
        .and_then(|r| r);
    if let Err(e) = accept_result {
        eprintln!("[device-bridge] accept loop ended: {e}");
    }
    let close_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().active_sessions != 0 {
        if tokio::time::Instant::now() >= close_deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let m = handle.metrics();
    let cpu_end = ffi::current_process_cpu_times().map_err(|e| format!("cpu_times: {e}"))?;
    let cpu_user_ms = (cpu_end.user_100ns.saturating_sub(cpu_start.user_100ns)) as f64 / 10_000.0;
    let cpu_kernel_ms =
        (cpu_end.kernel_100ns.saturating_sub(cpu_start.kernel_100ns)) as f64 / 10_000.0;
    let mem = ffi::current_process_memory().map_err(|e| format!("memory: {e}"))?;
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
    let frame_write_ms_mean = if m.frame_writes > 0 {
        m.frame_write_ns_total as f64 / m.frame_writes as f64 / 1_000_000.0
    } else {
        0.0
    };
    let (pushed, push_errors, evicted, gst_frames, qpc_push_p50, qpc_push_p95) = {
        let snap = pipeline.snapshot();
        let acc = acc.lock();
        match acc {
            Ok(a) => {
                // 相邻推帧 QPC 间隔（ms 分位）——生产节拍稳定性
                let mut gaps: Vec<u64> = a
                    .samples
                    .windows(2)
                    .map(|p| p[1].0.saturating_sub(p[0].0))
                    .collect();
                gaps.sort_unstable();
                let p = |q: f64| -> f64 {
                    if gaps.is_empty() {
                        0.0
                    } else {
                        gaps[((gaps.len() as f64) * q).clamp(0.0, (gaps.len() - 1) as f64) as usize]
                            as f64
                            / 1_000_000.0
                    }
                };
                (
                    a.pushed,
                    a.push_errors,
                    a.evicted,
                    snap.frames_received,
                    p(0.50),
                    p(0.95),
                )
            }
            Err(_) => (0, 0, 0, snap.frames_received, 0.0, 0.0),
        }
    };
    Ok(format!(
        "{{\"delivered_total\":{},\"dropped_total\":{},\"sessions_total\":{},\"rejected_total\":{},\"active_sessions\":{},\"generation\":{},\"frame_writes\":{},\"frame_write_ms_mean\":{:.4},\"frame_write_ms_max\":{:.4},\"gst_frames_received\":{gst_frames},\"pushed_total\":{pushed},\"push_errors\":{push_errors},\"producer_evicted\":{evicted},\"qpc_gap_ms_p50\":{qpc_push_p50:.3},\"qpc_gap_ms_p95\":{qpc_push_p95:.3},\"cpu_user_ms\":{cpu_user_ms:.1},\"cpu_kernel_ms\":{cpu_kernel_ms:.1},\"peak_working_set_mb\":{:.1},\"peak_private_mb\":{:.1}}}",
        m.delivered_total,
        m.dropped_total,
        m.sessions_total,
        m.rejected_total,
        m.active_sessions,
        args.generation,
        m.frame_writes,
        frame_write_ms_mean,
        m.frame_write_ns_max as f64 / 1_000_000.0,
        mb(mem.peak_working_set),
        mb(mem.peak_private_bytes),
    ))
}

fn run() -> Result<String, String> {
    let args = parse_args()?;
    if args.fps == 0 {
        return Err("--fps 必须为正".to_string());
    }
    if args.width == 0 || args.height == 0 {
        return Err("--width/--height 必须为正".to_string());
    }
    if u32::from(args.width) * u32::from(args.height) * 3 / 2 > ctl::limit::MAX_FRAME_PAYLOAD {
        return Err(format!(
            "{}x{} NV12 超出 MAX_FRAME_PAYLOAD({})",
            args.width,
            args.height,
            ctl::limit::MAX_FRAME_PAYLOAD
        ));
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?
        .block_on(serve(args))
}

fn main() {
    match run() {
        Ok(json) => {
            println!("{json}");
        }
        Err(e) => {
            eprintln!("gst-pipe-server: {e}");
            std::process::exit(1);
        }
    }
}
