//! 统一媒体源管理器（M1-T7，任务书 §3.4/§3.5）：Synthetic / Physical 两个源
//! 复用同一 FrameSink、同一 FrameEnvelope 出口（gst-adapter 唯一 GStreamer 平面，
//! 任务书 §3.4「不得复制独立媒体传输链路」）。
//!
//! 切换语义（任务书 §3.5）：
//! - 切换 = 停旧（有界，内部 5s）→ `generation` 加一 → `seq` 归零 → 建新 → 启动
//!   （FrameEnvelope 单调锚按 (generation, seq) 判定，跨代不回退）。
//! - 物理源构建/启动失败 → **自动降级**回测试卡并计数（原因随报告返回，不静默）；
//!   合成源构建失败（基础设施级故障）→ 返回错误，由调用方处置。
//! - 切换时延与降级计数可观测；占位帧在 DLL 侧由陈旧门产生并计数，本模块
//!   负责切换单侧的时延/降级账本。
//!
//! 串行化：切换与看门狗共用一把外部锁（生产者侧），本模块不加锁——单写者约定。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use gst_adapter::{PipelineConfig, VideoPipeline};

/// 源类型（manager 级；Physical 携带设备路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// 合成测试卡。
    Synthetic,
    /// 物理摄像头（路径须来自 discovery——虚拟设备已在枚举层排除）。
    Physical {
        /// MF 设备符号链接。
        device_path: String,
    },
}

/// 一次切换的报告（可观测账本）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchReport {
    /// 切换后 generation。
    pub generation: u64,
    /// 切换耗时（毫秒；停旧 + 建新 + 启动确认）。
    pub latency_ms: u64,
    /// 是否发生降级（物理源失败 → 自动回测试卡）。
    pub degraded: bool,
    /// 降级/失败原因（degraded=true 时非空）。
    pub detail: String,
}

/// 切换账本快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceManagerStats {
    /// 完成切换次数（含降级回退）。
    pub switches: u64,
    /// 物理源失败自动降级次数。
    pub fallbacks: u64,
    /// 最近一次切换耗时（毫秒；无切换为 0）。
    pub last_switch_latency_ms: u64,
}

/// 管理器错误（消息即诊断；不 panic）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError(pub String);

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SourceError {}

fn kind_to_spec(kind: &SourceKind) -> gst_adapter::SourceSpec {
    match kind {
        SourceKind::Synthetic => gst_adapter::SourceSpec::Synthetic,
        SourceKind::Physical { device_path } => gst_adapter::SourceSpec::Physical {
            device_path: device_path.clone(),
        },
    }
}

/// 统一媒体源管理器（单活跃源）。
pub struct SourceManager {
    current: Option<VideoPipeline>,
    kind: SourceKind,
    generation: Arc<AtomicU64>,
    seq: Arc<AtomicU64>,
    sink: gst_adapter::FrameSink,
    config_base: PipelineConfig,
    stats: SourceManagerStats,
}

impl SourceManager {
    /// 构建并启动初始源。`generation`/`seq` 原子量由本模块持有；生产者帧汇经
    /// [`SourceManager::generation_shared`] / [`SourceManager::seq_shared`] 取
    /// 同源原子量构造 FrameEnvelope（跨代不回退、代内单调）。
    ///
    /// # Errors
    /// 初始源构建/启动失败。
    pub fn new(
        initial: SourceKind,
        config_base: PipelineConfig,
        sink: gst_adapter::FrameSink,
        initial_generation: u64,
    ) -> Result<Self, SourceError> {
        let generation = Arc::new(AtomicU64::new(initial_generation));
        let seq = Arc::new(AtomicU64::new(0));
        Self::with_atomics(initial, config_base, sink, generation, seq)
    }

    /// 同 [`SourceManager::new`]，但由调用方注入 generation/seq 原子量——
    /// 帧汇闭包需与切换共享同一账本（gst-pipe-server 生产者场景）。
    ///
    /// # Errors
    /// 初始源构建/启动失败。
    pub fn with_atomics(
        initial: SourceKind,
        mut config_base: PipelineConfig,
        sink: gst_adapter::FrameSink,
        generation: Arc<AtomicU64>,
        seq: Arc<AtomicU64>,
    ) -> Result<Self, SourceError> {
        config_base.source = kind_to_spec(&initial);
        seq.store(0, Ordering::Relaxed);
        let p = VideoPipeline::build_with_frame_sink(config_base.clone(), Some(Arc::clone(&sink)))
            .map_err(|e| SourceError(format!("初始源构建失败: {e}")))?;
        p.start()
            .map_err(|e| SourceError(format!("初始源启动失败: {e}")))?;
        Ok(Self {
            current: Some(p),
            kind: initial,
            generation,
            seq,
            sink,
            config_base,
            stats: SourceManagerStats::default(),
        })
    }

    /// 当前管线（可能短暂为 None——仅切换失败的中间态；此时流已中断）。
    #[must_use]
    pub fn pipeline(&self) -> Option<&VideoPipeline> {
        self.current.as_ref()
    }

    /// 当前源类型。
    #[must_use]
    pub fn kind(&self) -> &SourceKind {
        &self.kind
    }

    /// 当前 generation（快照）。
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// generation 共享原子量（供帧汇构造 FrameEnvelope.generation）。
    #[must_use]
    pub fn generation_shared(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.generation)
    }

    /// seq 共享原子量（供帧汇构造 FrameEnvelope.seq；切换时归零）。
    #[must_use]
    pub fn seq_shared(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.seq)
    }

    /// 账本快照。
    #[must_use]
    pub fn stats(&self) -> SourceManagerStats {
        self.stats
    }

    /// 切换源。目标为 Physical 且构建/启动失败时**自动降级**回测试卡
    /// （报告 degraded=true + 原因）；目标为 Synthetic 失败则直接报错
    /// （无更安全的回退层——此时流已中断，调用方处置）。
    ///
    /// # Errors
    /// 合成源构建/启动失败（基础设施级），或物理源降级后回测试卡仍失败。
    pub fn switch_to(&mut self, next: SourceKind) -> Result<SwitchReport, SourceError> {
        match self.do_switch(next.clone()) {
            Ok(report) => Ok(report),
            Err(e) => {
                if let SourceKind::Physical { .. } = next {
                    // 物理源失败 → 自动降级回测试卡（任务书 §3.5）。
                    self.stats.fallbacks += 1;
                    let report = self.do_switch(SourceKind::Synthetic).map_err(|fe| {
                        SourceError(format!("降级失败: {fe}（物理源原失败: {}）", e.0))
                    })?;
                    Ok(SwitchReport {
                        degraded: true,
                        detail: e.0,
                        ..report
                    })
                } else {
                    Err(e)
                }
            }
        }
    }

    /// 停止并释放当前源（幂等；退出路径调用）。
    pub fn stop_current(&mut self) {
        if let Some(p) = self.current.take() {
            let _ = p.stop();
        }
    }

    fn do_switch(&mut self, next: SourceKind) -> Result<SwitchReport, SourceError> {
        let began = Instant::now();
        if let Some(p) = self.current.take() {
            let _ = p.stop(); // 有界（内部 5s 状态确认超时）
        }
        let next_gen = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.seq.store(0, Ordering::Relaxed);
        let mut cfg = self.config_base.clone();
        cfg.source = kind_to_spec(&next);
        let p = VideoPipeline::build_with_frame_sink(cfg, Some(Arc::clone(&self.sink))).map_err(
            |e| {
                // 构建失败：回滚代际（本代未产出任何帧），账本一致。
                self.generation.store(next_gen - 1, Ordering::Relaxed);
                SourceError(format!("构建 {next:?} 失败: {e}"))
            },
        )?;
        p.start().map_err(|e| {
            self.generation.store(next_gen - 1, Ordering::Relaxed);
            SourceError(format!("启动 {next:?} 失败: {e}"))
        })?;
        let latency = began.elapsed().as_millis() as u64;
        self.kind = next;
        self.stats.switches += 1;
        self.stats.last_switch_latency_ms = latency;
        Ok(SwitchReport {
            generation: next_gen,
            latency_ms: latency,
            degraded: false,
            detail: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{SourceError, SourceKind, SourceManager};
    use gst_adapter::PipelineConfig;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Result → panic 助手（测试专用）。
    fn ok<T, E: std::fmt::Display>(r: Result<T, E>) -> T {
        r.unwrap_or_else(|e| panic!("unexpected error: {e}"))
    }

    /// 取一台物理设备（本机 HP 5MP；无物理设备返回 None 由调用方跳过并说明）。
    fn first_physical() -> Option<String> {
        let (cams, _) = gst_adapter::discover_physical_cameras().ok()?;
        cams.into_iter().next().map(|c| c.device_path)
    }

    /// 帧计数 sink（只计帧长；物理画面内容不落盘、不断言——隐私纪律）。
    fn counting_sink() -> (gst_adapter::FrameSink, Arc<Mutex<Vec<usize>>>) {
        let got: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
        let cb = Arc::clone(&got);
        let sink: gst_adapter::FrameSink = Arc::new(move |f| {
            if let Ok(mut g) = cb.lock() {
                g.push(f.data.len());
            }
        });
        (sink, got)
    }

    /// 在超时内等帧数达到 `base + min`（50ms 轮询；8s 上限）。
    fn wait_frames(got: &Mutex<Vec<usize>>, base: usize, min: usize) {
        let began = Instant::now();
        loop {
            let n = got.lock().map(|g| g.len()).unwrap_or(0);
            if n >= base + min {
                return;
            }
            if began.elapsed() > Duration::from_secs(8) {
                panic!("timeout waiting for frames: have {n}, want {}+{min}", base);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// 合成 ↔ 物理切换：generation 递增、账本计数、两侧均有帧流出。
    /// **CI 级证据**：本测试验证切换机制本身；OS 级消费验证归真机验收（P4）。
    #[test]
    fn switch_synthetic_physical_synthetic() {
        let Some(device) = first_physical() else {
            eprintln!("SKIP: no physical camera on this machine");
            return;
        };
        let (sink, got) = counting_sink();
        let mut m = ok(SourceManager::new(
            SourceKind::Synthetic,
            PipelineConfig::default_720p30(),
            sink,
            1,
        ));
        assert_eq!(m.generation(), 1);
        wait_frames(&got, 5, 0);
        let base = got.lock().map(|g| g.len()).unwrap_or(0);

        // → 物理：gen=2，非降级，有物理帧。
        let r1 = ok(m.switch_to(SourceKind::Physical {
            device_path: device,
        }));
        assert_eq!(r1.generation, 2);
        assert!(!r1.degraded);
        assert!(r1.latency_ms > 0);
        assert!(
            matches!(m.kind(), SourceKind::Physical { .. }),
            "切换后应为物理源"
        );
        wait_frames(&got, 5, base);

        // → 合成：gen=3，合成帧恢复。
        let r2 = ok(m.switch_to(SourceKind::Synthetic));
        assert_eq!(r2.generation, 3);
        assert!(matches!(m.kind(), SourceKind::Synthetic));
        wait_frames(&got, 5, base + 10);

        let st = m.stats();
        assert_eq!(st.switches, 2);
        assert_eq!(st.fallbacks, 0);
        assert_eq!(m.generation(), 3);
        m.stop_current();
    }

    /// 物理源路径无效 → 自动降级回测试卡（degraded 报告 + fallback 计数 +
    /// 合成帧继续流出；代际回滚后合成成功占 gen=2）。
    #[test]
    fn bogus_physical_falls_back_to_synthetic() {
        let (sink, got) = counting_sink();
        let mut m = ok(SourceManager::new(
            SourceKind::Synthetic,
            PipelineConfig::default_720p30(),
            sink,
            1,
        ));
        let base = got.lock().map(|g| g.len()).unwrap_or(0);
        let r = ok(m.switch_to(SourceKind::Physical {
            device_path: r"\\?\bogus#not-a-device".to_string(),
        }));
        assert!(r.degraded, "无效物理路径必须降级");
        assert!(!r.detail.is_empty());
        assert_eq!(
            r.generation, 2,
            "物理构建/启动失败代际回滚，合成成功占 gen=2"
        );
        assert!(matches!(m.kind(), SourceKind::Synthetic));
        let st = m.stats();
        assert_eq!(st.fallbacks, 1);
        // switches 只计成功切换：物理尝试失败（计入 fallbacks）+ 降级合成成功（+1）。
        assert_eq!(st.switches, 1);
        wait_frames(&got, 5, base);
        m.stop_current();
    }

    /// seq 归零断言：切换后新代 seq==0（生产者闭包 fetch_add 后首帧 seq==1）。
    #[test]
    fn seq_resets_per_generation() {
        let (sink, _got) = counting_sink();
        let mut m = ok(SourceManager::new(
            SourceKind::Synthetic,
            PipelineConfig::default_720p30(),
            sink,
            5,
        ));
        let gen = m.generation_shared();
        let seq = m.seq_shared();
        assert_eq!(gen.load(Ordering::Relaxed), 5);
        let _ = seq.fetch_add(1, Ordering::Relaxed);
        assert_eq!(seq.load(Ordering::Relaxed), 1);
        let _ = ok(m.switch_to(SourceKind::Synthetic));
        assert_eq!(gen.load(Ordering::Relaxed), 6);
        assert_eq!(seq.load(Ordering::Relaxed), 0);
        m.stop_current();
    }

    /// SourceError Display 不 panic（消息即诊断）。
    #[test]
    fn source_error_display() {
        let e = SourceError("测试诊断".to_string());
        assert!(format!("{e}").contains("测试诊断"));
    }
}
