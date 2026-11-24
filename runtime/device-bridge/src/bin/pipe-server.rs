//! pipe-server — 独立进程 Named Pipe 服务端（M1-T4 §3「真实双进程」入口）。
//!
//! 用法：
//! ```text
//! pipe-server --name <\\.\pipe\x> [--frames N] [--size B] [--fps 30]
//!             [--format nv12|bgra] [--width W] [--height H] [--sddl <SDDL>]
//! ```
//! 推送 `--frames` 帧后优雅 SHUTDOWN；stdout 输出单行 JSON 指标；退出码 0=成功。
//! payload 图案 = `(seq & 0xFF)` 重复（客户端据此校验传输保真）；
//! `pts_ns` = 推送时刻 QPC（跨进程时延基准，与客户端同钟）。

use std::time::Duration;

use device_bridge::control as ctl;
use device_bridge::ffi;
use device_bridge::server::{spawn_server, ServerConfig};
use media_core::prelude::{EnvelopePixelFormat, FrameEnvelope, PlaneLayout};

fn main() {
    match run() {
        Ok(json) => {
            println!("{json}");
        }
        Err(e) => {
            eprintln!("pipe-server: {e}");
            std::process::exit(1);
        }
    }
}

struct Args {
    name: String,
    frames: u64,
    size: Option<u32>,
    fps: u32,
    nv12: bool,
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
    let mut frames = 30u64;
    let mut size: Option<u32> = None;
    let mut fps = 30u32;
    let mut nv12 = false;
    let mut width = 4u16;
    let mut height = 4u16;
    let mut sddl: Option<String> = None;
    let mut generation = 1u64;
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
            "--frames" => frames = val(&argv, &mut i)?.parse().map_err(|_| "--frames 非法")?,
            "--size" => size = Some(val(&argv, &mut i)?.parse().map_err(|_| "--size 非法")?),
            "--fps" => fps = val(&argv, &mut i)?.parse().map_err(|_| "--fps 非法")?,
            "--format" => {
                nv12 = match val(&argv, &mut i)?.as_str() {
                    "nv12" => true,
                    "bgra" => false,
                    other => return Err(format!("--format 不支持 {other}（nv12|bgra）")),
                };
            }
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
        // 管道名归一化（补 `\\.\pipe\` 前缀 / 修复 shell 反斜杠折叠）
        name: device_bridge::client::full_pipe_name(name.ok_or_else(|| "缺少 --name".to_string())?),
        frames,
        size,
        fps,
        nv12,
        width,
        height,
        sddl,
        generation,
    })
}

/// 几何必需字节数（payload 下限；decode 校验 required ≤ payload_len）。
fn required_bytes(args: &Args) -> u32 {
    let w = u32::from(args.width);
    let h = u32::from(args.height);
    if args.nv12 {
        w * h * 3 / 2
    } else {
        w * h * 4
    }
}

fn envelope_of(args: &Args, seq: u64, gen: u64, pts_ns: u64, payload_len: u32) -> FrameEnvelope {
    let w = u32::from(args.width);
    let h = u32::from(args.height);
    let (format, planes) = if args.nv12 {
        (
            EnvelopePixelFormat::Nv12,
            [
                PlaneLayout {
                    stride: w,
                    offset: 0,
                },
                PlaneLayout {
                    stride: w,
                    offset: w * h,
                },
                PlaneLayout::ZERO,
                PlaneLayout::ZERO,
            ],
        )
    } else {
        (
            EnvelopePixelFormat::Bgra,
            [
                PlaneLayout {
                    stride: w * 4,
                    offset: 0,
                },
                PlaneLayout::ZERO,
                PlaneLayout::ZERO,
                PlaneLayout::ZERO,
            ],
        )
    };
    FrameEnvelope {
        seq,
        generation: gen,
        pts_ns,
        duration_ns: 33_333_333,
        graph_version: args.generation,
        format,
        width: args.width,
        height: args.height,
        planes,
        payload_len,
    }
}

async fn serve(args: Args) -> Result<String, String> {
    let sddl = match args.sddl.clone() {
        Some(s) => Some(s),
        None => {
            // 缺省 DACL：本进程用户 GRGW（跨进程冒烟与 T8 基线场景）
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
        format: if args.nv12 {
            EnvelopePixelFormat::Nv12
        } else {
            EnvelopePixelFormat::Bgra
        },
        width: args.width,
        height: args.height,
        fps_milli: args.fps * 1000,
        graph_version: args.generation,
        max_frame_bytes: ctl::limit::MAX_FRAME_PAYLOAD,
    });

    let payload_len = args.size.unwrap_or_else(|| required_bytes(&args));
    let mut payload = vec![0u8; payload_len as usize];
    let gen = args.generation;

    // 等待会话建立（有界 10s）——无消费者时推帧会被 DropOldest 丢弃（设计行为，
    // 但生产/测量语义都要求「会话后推帧」）。等「注册」（registered_sessions，
    // 握手完成并挂上扇出队列）而非 accept 计数：多会话语义下注册前的 push
    // 按实时丢弃，不等注册会白丢开头若干帧（M1-T6 KI-G0-2）。
    let session_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while handle.registered_sessions() == 0 {
        if tokio::time::Instant::now() >= session_deadline {
            return Err("等待会话超时（10s）".to_string());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // CPU/内存采样基线（perf 计量窗口起点 = 推帧开始）
    let cpu_start = ffi::current_process_cpu_times().map_err(|e| format!("cpu_times: {e}"))?;
    let tick = Duration::from_millis(u64::from((1000 / args.fps.max(1)).max(1)));
    let mut ticker = tokio::time::interval(tick);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // 分段计时样本（PERF_PLAN v1.1 §4.4）：段1 生成+填充 / 段2 编码+入队
    let mut gen_ns: Vec<u64> = Vec::with_capacity(args.frames as usize);
    let mut push_ns: Vec<u64> = Vec::with_capacity(args.frames as usize);
    for seq in 1..=args.frames {
        ticker.tick().await;
        let pts = ffi::qpc_now_ns().map_err(|e| format!("QPC: {e}"))?;
        let t_gen_start = ffi::qpc_now_ns().map_err(|e| format!("QPC: {e}"))?;
        let env = envelope_of(&args, seq, gen, pts, payload_len);
        payload.fill((seq & 0xFF) as u8);
        let t_gen_done = ffi::qpc_now_ns().map_err(|e| format!("QPC: {e}"))?;
        gen_ns.push(t_gen_done - t_gen_start);
        let t_push_start = ffi::qpc_now_ns().map_err(|e| format!("QPC: {e}"))?;
        handle
            .push_frame(&env, &payload)
            .map_err(|e| format!("push {seq}: {e:?}"))?;
        let t_push_done = ffi::qpc_now_ns().map_err(|e| format!("QPC: {e}"))?;
        push_ns.push(t_push_done - t_push_start);
    }
    // 排空队列再 SHUTDOWN（有界 2s）——测量语义要求全部帧送达；
    // 传输层语义保留「SHUTDOWN 即停」（biased select 下尾帧可滞留，属设计行为）
    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().delivered_total < args.frames {
        if tokio::time::Instant::now() >= drain_deadline {
            break;
        }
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
    // 等会话任务处理完 EOF（有界 2s）——metrics 快照须反映「会话已关」终态
    let close_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().active_sessions != 0 {
        if tokio::time::Instant::now() >= close_deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let m = handle.metrics();
    // perf 计量：CPU 增量（user+kernel 100ns → ms）与内存峰值（字节 → MB）
    let cpu_end = ffi::current_process_cpu_times().map_err(|e| format!("cpu_times: {e}"))?;
    let cpu_user_ms = (cpu_end.user_100ns.saturating_sub(cpu_start.user_100ns)) as f64 / 10_000.0;
    let cpu_kernel_ms =
        (cpu_end.kernel_100ns.saturating_sub(cpu_start.kernel_100ns)) as f64 / 10_000.0;
    let mem = ffi::current_process_memory().map_err(|e| format!("memory: {e}"))?;
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
    // 分段计时汇总（PERF_PLAN v1.1 §4.4；段3s 为原子累计的均值/最大）
    let frame_write_ms_mean = if m.frame_writes > 0 {
        m.frame_write_ns_total as f64 / m.frame_writes as f64 / 1_000_000.0
    } else {
        0.0
    };
    Ok(format!(
        "{{\"delivered_total\":{},\"dropped_total\":{},\"sessions_total\":{},\"rejected_total\":{},\"active_sessions\":{},\"generation\":{},\"gen_fill_ms_p50\":{:.4},\"gen_fill_ms_p95\":{:.4},\"push_ms_p50\":{:.4},\"push_ms_p95\":{:.4},\"frame_writes\":{},\"frame_write_ms_mean\":{:.4},\"frame_write_ms_max\":{:.4},\"cpu_user_ms\":{cpu_user_ms:.1},\"cpu_kernel_ms\":{cpu_kernel_ms:.1},\"peak_working_set_mb\":{:.1},\"peak_private_mb\":{:.1}}}",
        m.delivered_total,
        m.dropped_total,
        m.sessions_total,
        m.rejected_total,
        m.active_sessions,
        args.generation,
        device_bridge::stages::percentile_ms(&gen_ns, 0.50),
        device_bridge::stages::percentile_ms(&gen_ns, 0.95),
        device_bridge::stages::percentile_ms(&push_ns, 0.50),
        device_bridge::stages::percentile_ms(&push_ns, 0.95),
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
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?
        .block_on(serve(args))
}
