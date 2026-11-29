//! gst-pipe-server — 真实 GStreamer 管线帧源 → Named Pipe（M1-T6 建链，M1-T7 双源）。
//!
//! 链路（gst-adapter 是唯一 GStreamer 平面；FrameSink 委托构造）：
//! `源(videotestsrc|mfvideosrc) → videoconvert → capsfilter(NV12 WxH@fps)`
//! `→ queue(leaky=downstream) → appsink → [SinkFrame] → FrameEnvelope → 服务器有界队列`
//!
//! M1-T7 新增（任务书 §3.2–3.6）：
//! - `--source synthetic|physical`（默认 synthetic）；`--device <MF设备路径>`
//!   （physical 必填；经 discovery 校验且虚拟设备已在枚举层排除——防自采集递归）。
//! - 源切换：stdin `switch physical|synthetic`——generation 加一、seq 归零重计；
//!   切换时延/降级计数随退出 JSON 输出（任务书 §3.5）。
//! - 授权状态机（media_core::capture_auth）：stdin `auth grant|revoke`；revoke
//!   立即停物理采集回测试卡；grant 后按授权策略恢复物理采集。物理源**必须显式
//!   授权**（启动 `--source physical` 或 stdin `auth grant`）。
//! - 故障降级：看门狗轮询物理管线状态，Error 即 `device_lost` + 自动回测试卡。
//!
//! 用法：
//! ```text
//! gst-pipe-server --name <\\.\pipe\x> [--width 1280 --height 720 --fps 30]
//!                 [--frames N]  （0 = 无限运行，Ctrl-C/stdin quit 优雅收尾；taskkill = 硬杀）
//!                 [--sddl <SDDL>]（缺省 = 属主 GRGW——负向 fail-closed 实测用）
//!                 [--generation 1]
//!                 [--source synthetic|physical] [--device <MF设备路径>]
//! ```
//! 优雅收尾输出单行 JSON 指标；硬杀无输出（故障注入预期）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use device_bridge::control as ctl;
use device_bridge::ffi;
use device_bridge::server::{spawn_server, ServerConfig};
use device_bridge::source_manager::{SourceError, SourceKind, SourceManager, SourceManagerStats};
use gst_adapter::{FrameSink, PipelineConfig};
use media_core::capture_auth::{CaptureAuthMachine, CaptureAuthState};
use media_core::policy::{FramePolicy, PixelFormat};
use media_core::prelude::{EnvelopePixelFormat, FrameEnvelope, PlaneLayout};

/// 源选择参数（CLI 级）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceArg {
    /// 合成测试卡（默认；备用源）。
    Synthetic,
    /// 物理摄像头（显式授权语义：传递本参数即授权采集）。
    Physical,
}

struct Args {
    name: String,
    frames: u64,
    fps: u32,
    width: u16,
    height: u16,
    sddl: Option<String>,
    generation: u64,
    source: SourceArg,
    device: Option<String>,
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
    let mut source = SourceArg::Synthetic;
    let mut device: Option<String> = None;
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
            "--source" => {
                let v = val(&argv, &mut i)?;
                source = match v.as_str() {
                    "synthetic" => SourceArg::Synthetic,
                    "physical" => SourceArg::Physical,
                    other => return Err(format!("--source 非法（synthetic|physical）: {other}")),
                };
            }
            "--device" => device = Some(val(&argv, &mut i)?),
            other => return Err(format!("未知参数 {other}")),
        }
        i += 1;
    }
    if matches!(source, SourceArg::Physical) && device.is_none() {
        return Err("--source physical 需要 --device <MF设备路径>（用枚举工具取得）".to_string());
    }
    if matches!(source, SourceArg::Synthetic) && device.is_some() {
        return Err("--device 仅在 --source physical 下有效".to_string());
    }
    Ok(Args {
        name: device_bridge::client::full_pipe_name(name.ok_or_else(|| "缺少 --name".to_string())?),
        frames,
        fps,
        width,
        height,
        sddl,
        generation,
        source,
        device,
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

/// stdin 命令（操作者本地控制面；不改 Named Pipe 协议——任务书「不重构 IPC」）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum StdinCmd {
    SwitchSynthetic,
    SwitchPhysical,
    AuthGrant,
    AuthRevoke,
    Quit,
}

fn parse_stdin_cmd(line: &str) -> Result<StdinCmd, String> {
    match line.trim() {
        "switch synthetic" => Ok(StdinCmd::SwitchSynthetic),
        "switch physical" => Ok(StdinCmd::SwitchPhysical),
        "auth grant" => Ok(StdinCmd::AuthGrant),
        "auth revoke" => Ok(StdinCmd::AuthRevoke),
        "quit" => Ok(StdinCmd::Quit),
        other => Err(format!(
            "未知命令 {other:?}（可用: switch physical|synthetic, auth grant|revoke, quit）"
        )),
    }
}

/// 命令处理后的切换目标信号（auth 段产出；manager 段消费）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingTarget {
    Synthetic,
    Physical,
}

/// 物理源授权前置校验 + 状态推进（严格：未授权的物理切换被拒绝，不静默授权）。
/// Unavailable（看门狗 device_lost 后）→ device_restored + activate = 按授权
/// 策略恢复采集（任务书 §3.5/§3.6）。
fn ensure_physical_allowed(machine: &mut CaptureAuthMachine) -> Result<(), String> {
    match machine.state() {
        CaptureAuthState::Authorized => machine
            .activate()
            .map(|_| ())
            .map_err(|e| format!("activate 失败: {e}")),
        CaptureAuthState::Active => Ok(()),
        CaptureAuthState::Unavailable => machine
            .device_restored()
            .map_err(|e| format!("device_restored 失败: {e}"))
            .and_then(|_| {
                machine
                    .activate()
                    .map(|_| ())
                    .map_err(|e| format!("activate 失败: {e}"))
            }),
        CaptureAuthState::Unauthorized | CaptureAuthState::Revoked => Err(format!(
            "物理源未授权（当前 {:?}）：先执行 auth grant（任务书 §3.6 显式授权）",
            machine.state()
        )),
    }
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
    let duration_ns = 1_000_000_000u64 / u64::from(args.fps.max(1));

    // 物理源授权（启动即显式授权语义；--source physical = 操作者授权采集）。
    // Arc<Mutex<>>：主循环（stdin 命令）与看门狗共享；锁序约定——auth 与 manager
    // 永不同时持有（先取 auth 推进状态并释放，再取 manager 切换）。
    let auth = Arc::new(Mutex::new(CaptureAuthMachine::new()));
    let initial_kind = match (&args.source, &args.device) {
        (SourceArg::Physical, Some(device)) => {
            // discovery 校验：设备必须在物理列表（虚拟已排除；防自采集递归）。
            let (cams, excluded) =
                gst_adapter::discover_physical_cameras().map_err(|e| format!("枚举失败: {e}"))?;
            if !cams.iter().any(|c| &c.device_path == device) {
                return Err(format!(
                    "--device 不在物理枚举中（虚拟排除计数={excluded}；可用设备={}）",
                    cams.iter()
                        .map(|c| c.display_name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            {
                let mut guard = auth.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.grant().map_err(|e| format!("授权失败: {e}"))?;
                guard.activate().map_err(|e| format!("激活失败: {e}"))?;
            }
            SourceKind::Physical {
                device_path: device.clone(),
            }
        }
        _ => SourceKind::Synthetic,
    };

    // 会话先于采集（有界 10s）——无消费者时快速失败（M1-T6 运维语义保持）；
    // 帧按实时语义推送（无会话期间按丢弃计，绝不为未来会话缓存陈旧帧）。
    let session_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while handle.registered_sessions() == 0 {
        if tokio::time::Instant::now() >= session_deadline {
            return Err("等待会话超时（10s）".to_string());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 共享账本原子量（manager 与帧汇闭包同源）。
    let gen_shared = Arc::new(AtomicU64::new(args.generation));
    let seq_shared = Arc::new(AtomicU64::new(0));

    let h_cb = handle.clone();
    let acc_cb = Arc::clone(&acc);
    let gen_cb = Arc::clone(&gen_shared);
    let seq_cb = Arc::clone(&seq_shared);
    let sink: FrameSink = Arc::new(move |f: &gst_adapter::SinkFrame<'_>| {
        let s = seq_cb.fetch_add(1, Ordering::Relaxed) + 1;
        let generation = gen_cb.load(Ordering::Relaxed);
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
        width: u32::from(args.width),
        height: u32::from(args.height),
        fps: args.fps,
        format: PixelFormat::Nv12,
    };
    let pconf = PipelineConfig {
        policy,
        ..PipelineConfig::default_720p30()
    };
    let manager = Arc::new(Mutex::new(
        SourceManager::with_atomics(
            initial_kind,
            pconf,
            Arc::clone(&sink),
            Arc::clone(&gen_shared),
            Arc::clone(&seq_shared),
        )
        .map_err(|SourceError(e)| format!("source manager: {e}"))?,
    ));

    // stdin 命令通道（操作者本地控制面）。
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<StdinCmd>();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) if l.trim().is_empty() => continue,
                Ok(l) => match parse_stdin_cmd(&l) {
                    Ok(cmd) => {
                        let is_quit = matches!(cmd, StdinCmd::Quit);
                        if cmd_tx.send(cmd).is_err() || is_quit {
                            return; // 主循环已退出 / quit 已投递
                        }
                    }
                    Err(e) => eprintln!("[stdin] {e}"),
                },
                Err(_) => return, // stdin 关闭：守护线程退出
            }
        }
    });

    // Ctrl-C → 优雅退出标记（与 stdin quit 等效）。
    let quit = Arc::new(AtomicBool::new(false));
    {
        let quit_cb = Arc::clone(&quit);
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            quit_cb.store(true, Ordering::Relaxed);
        });
    }

    // 看门狗 v2（真机 2026-11-28 发现驱动）：OS 权限撤销（隐私开关）表现为
    // **静默停帧**——设备从枚举消失、帧停止前进而管线仍显示 PLAYING、无 bus
    // Error 事件；仅盯 Error 状态抓不到。v2 = Error 状态 + 停帧双检测：
    // frames_received 连续 6 轮（500ms 轮询 ≈ 3s）不前进即判停帧 → device_lost
    // + 降级测试卡。锁序：检查（manager 短锁）→ auth 推进（auth 短锁）→ 降级。
    {
        let mgr = Arc::clone(&manager);
        let auth_cb = Arc::clone(&auth);
        let quit_cb = Arc::clone(&quit);
        tokio::spawn(async move {
            let mut last_frames: Option<u64> = None;
            let mut stall_polls = 0u32;
            while !quit_cb.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let (physical_errored, physical_playing, frames_now) = {
                    let Ok(m) = mgr.lock() else {
                        continue;
                    };
                    if !matches!(m.kind(), SourceKind::Physical { .. }) {
                        (false, false, 0u64)
                    } else {
                        let st = m.pipeline().and_then(|p| p.state().ok());
                        let fr = m
                            .pipeline()
                            .map(|p| p.snapshot().frames_received)
                            .unwrap_or(0);
                        (
                            st.as_ref().is_some_and(|s| {
                                matches!(s, gst_adapter::LifecycleState::Error(_))
                            }),
                            st.as_ref()
                                .is_some_and(|s| matches!(s, gst_adapter::LifecycleState::Playing)),
                            fr,
                        )
                    }
                };
                if !physical_playing && !physical_errored {
                    // 非物理源或物理源未在 PLAYING（切走/构建中）——停帧计数复位。
                    last_frames = None;
                    stall_polls = 0;
                    continue;
                }
                // 物理源 PLAYING：停帧检测（OS 撤销权限 = 静默停帧）。
                let advanced = last_frames.is_none_or(|lf| frames_now > lf);
                last_frames = Some(frames_now);
                if advanced {
                    stall_polls = 0;
                    continue;
                }
                stall_polls += 1;
                let stalled = stall_polls >= 6; // ≈3 s 无新帧
                if !stalled && !physical_errored {
                    continue;
                }
                let reason = if physical_errored {
                    "物理管线 Error"
                } else {
                    "物理源停帧（≈3s 无新帧；典型=OS 撤销摄像头权限/设备移除）"
                };
                eprintln!("[watchdog] {reason} → device_lost + 降级测试卡");
                stall_polls = 0;
                last_frames = None;
                {
                    let mut guard = auth_cb
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Err(e) = guard.device_lost() {
                        eprintln!("[watchdog] device_lost 状态推进备注: {e}");
                    }
                }
                let Ok(mut m) = mgr.lock() else {
                    continue;
                };
                match m.switch_to(SourceKind::Synthetic) {
                    Ok(r) => eprintln!(
                        "[watchdog] 降级完成 gen={} latency={}ms detail={reason}",
                        r.generation, r.latency_ms
                    ),
                    Err(SourceError(e)) => eprintln!("[watchdog] 降级失败: {e}"),
                }
            }
        });
    }

    let cpu_start = ffi::current_process_cpu_times().map_err(|e| format!("cpu_times: {e}"))?;

    // 运行主循环：配额 / stdin 命令 / 退出标记 统一轮询（5ms；auth 与 manager
    // 锁永不同时持有）。
    let quota_limit = Duration::from_secs(2 * args.frames / u64::from(args.fps.max(1)) + 10);
    let quota_deadline = tokio::time::Instant::now() + quota_limit;
    let mut auth_final_note = String::new();
    loop {
        // stdin 命令排空（auth 推进与 manager 切换分离——零锁嵌套）。
        while let Ok(cmd) = cmd_rx.try_recv() {
            // ── auth 段（先取 auth 锁，用完即放）──
            let auth_action: Result<Option<PendingTarget>, String> = {
                let mut guard = auth.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                match cmd {
                    // T1.3（P2-7 真因修复）：Quit 必须置退出标记——此前
                    // Ok(None) 只跳过 manager 段，退出标记从未置位 → 主循环
                    // 永不 break → 优雅退出挂起。
                    StdinCmd::Quit => {
                        quit.store(true, Ordering::Relaxed);
                        Ok(None)
                    }
                    StdinCmd::SwitchSynthetic => {
                        let _ = guard.deactivate(); // Active → Authorized（未激活则忽略）
                        Ok(Some(PendingTarget::Synthetic))
                    }
                    StdinCmd::SwitchPhysical => {
                        ensure_physical_allowed(&mut guard).map(|_| Some(PendingTarget::Physical))
                    }
                    StdinCmd::AuthGrant => match guard.grant() {
                        Ok(_) => {
                            auth_final_note = "granted".to_string();
                            eprintln!("[auth] granted ({:?})", guard.state());
                            // 按授权策略恢复：启动意图为物理源且当前在测试卡时，
                            // 授权后自动恢复采集（任务书 §3.5）。
                            if matches!(args.source, SourceArg::Physical) {
                                ensure_physical_allowed(&mut guard)
                                    .map(|_| Some(PendingTarget::Physical))
                            } else {
                                Ok(None)
                            }
                        }
                        Err(e) => Err(format!("[auth] grant 非法: {e}")),
                    },
                    StdinCmd::AuthRevoke => match guard.revoke() {
                        Ok(_) => {
                            auth_final_note = "revoked".to_string();
                            eprintln!("[auth] revoked ({:?})——立即停物理采集", guard.state());
                            Ok(Some(PendingTarget::Synthetic))
                        }
                        Err(e) => Err(format!("[auth] revoke 非法: {e}")),
                    },
                }
            };
            // ── manager 段（auth 锁已释放）──
            match auth_action {
                Err(e) => eprintln!("{e}"),
                Ok(None) => {}
                Ok(Some(target)) => {
                    let mut m = manager
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let kind = match target {
                        PendingTarget::Synthetic => SourceKind::Synthetic,
                        PendingTarget::Physical => match &args.device {
                            Some(d) => SourceKind::Physical {
                                device_path: d.clone(),
                            },
                            None => {
                                eprintln!("[switch] 无 --device，无法切换物理源");
                                continue;
                            }
                        },
                    };
                    match m.switch_to(kind) {
                        Ok(r) => {
                            eprintln!(
                                "[switch] → {:?} gen={} latency={}ms degraded={}",
                                m.kind(),
                                r.generation,
                                r.latency_ms,
                                r.degraded
                            );
                            if r.degraded {
                                // T1.1-7 一致性：物理启动失败降级后，授权状态
                                // 与实际采集对齐（不再标记为采集中）。
                                let mut guard =
                                    auth.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                                if guard.deactivate().is_ok() {
                                    eprintln!("[auth] 降级后 deactivate（采集状态对齐）");
                                }
                            }
                            // T1.1-5：撤销路径显式清退在途物理帧（不依赖自然过期）。
                            if matches!(target, PendingTarget::Synthetic) {
                                let (sessions, frames) = handle.purge_queues();
                                if frames > 0 {
                                    eprintln!("[purge] 清退 {sessions} 会话 {frames} 帧在途积压");
                                }
                            }
                        }
                        Err(SourceError(e)) => eprintln!("[switch] 失败: {e}"),
                    }
                }
            }
        }

        if quit.load(Ordering::Relaxed) {
            break;
        }
        let done = acc.lock().map(|a| a.pushed >= args.frames).unwrap_or(false);
        if args.frames > 0 && (done || tokio::time::Instant::now() >= quota_deadline) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 先取快照与账本（stop_current 会释放管线句柄——快照必须在其之前）。
    let (pushed, push_errors, evicted, gst_frames, qpc_push_p50, qpc_push_p95) = {
        let snap = {
            let mgr = manager
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            mgr.pipeline().map(|p| p.snapshot())
        };
        let gst_frames = snap.as_ref().map(|s| s.frames_received).unwrap_or(0);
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
                    gst_frames,
                    p(0.50),
                    p(0.95),
                )
            }
            Err(_) => (0, 0, 0, gst_frames, 0.0, 0.0),
        }
    };
    let sm_stats = manager
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .stats();
    let SourceManagerStats {
        switches,
        fallbacks,
        last_switch_latency_ms,
    } = sm_stats;

    // ── 优雅退出（P2-7：阶段化耗时定位——任一段超 5s 即挂起点可见）──
    let exit_began = std::time::Instant::now();
    let stage = |name: &str, began: std::time::Instant| {
        eprintln!("[exit] {name} at {}ms", began.elapsed().as_millis() as u64);
        std::time::Instant::now()
    };
    let t0 = std::time::Instant::now();
    eprintln!("[exit] loop break at 0ms");
    manager
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .stop_current();
    let t0 = stage("stop_current", t0);
    // 排空队列再 SHUTDOWN（有界 2s）
    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().active_sessions != 0 && tokio::time::Instant::now() < drain_deadline {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let t0 = stage("drain_sessions", t0);
    handle.shutdown(ctl::ShutdownReason::Normal).await;
    let t0 = stage("shutdown", t0);
    // accept 循环的最终结果必须显形（真机 2026-11-24：监听死亡曾被 let _ 吞掉）
    let accept_result: Result<(), String> = join
        .await
        .map_err(|e| format!("accept join: {e}"))
        .and_then(|r| r);
    let t0 = stage("accept_join", t0);
    if let Err(e) = accept_result {
        eprintln!("[device-bridge] accept loop ended: {e}");
    }
    let close_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while handle.metrics().active_sessions != 0 {
        if tokio::time::Instant::now() >= close_deadline {
            eprintln!("[exit] 会话关闭超 2s（强制收尾）");
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    stage("session_close", t0);
    eprintln!("[exit] total {}ms", exit_began.elapsed().as_millis() as u64);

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
    Ok(format!(
        "{{\"delivered_total\":{},\"dropped_total\":{},\"sessions_total\":{},\"rejected_total\":{},\"active_sessions\":{},\"generation\":{},\"frame_writes\":{},\"frame_write_ms_mean\":{:.4},\"frame_write_ms_max\":{:.4},\"gst_frames_received\":{gst_frames},\"pushed_total\":{pushed},\"push_errors\":{push_errors},\"producer_evicted\":{evicted},\"qpc_gap_ms_p50\":{qpc_push_p50:.3},\"qpc_gap_ms_p95\":{qpc_push_p95:.3},\"cpu_user_ms\":{cpu_user_ms:.1},\"cpu_kernel_ms\":{cpu_kernel_ms:.1},\"peak_working_set_mb\":{:.1},\"peak_private_mb\":{:.1},\"switches\":{switches},\"fallbacks\":{fallbacks},\"last_switch_ms\":{last_switch_latency_ms},\"gen_final\":{},\"auth_final\":\"{}{}\"}}",
        m.delivered_total,
        m.dropped_total,
        m.sessions_total,
        m.rejected_total,
        m.active_sessions,
        gen_shared.load(Ordering::Relaxed),
        m.frame_writes,
        frame_write_ms_mean,
        m.frame_write_ns_max as f64 / 1_000_000.0,
        mb(mem.peak_working_set),
        mb(mem.peak_private_bytes),
        gen_shared.load(Ordering::Relaxed),
        auth_final_note,
        {
            let guard = auth
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            format!("{:?}", guard.state()).replace('"', "")
        },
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
