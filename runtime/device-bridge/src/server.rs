//! Named Pipe 服务端（M1-T4，ADR-012 D1/D2；协议 = contracts/ipc/control-v0.1）。
//!
//! 职责边界：
//! - **创建即安全**（ADR-012 S2/S3）：实例由 [`crate::ffi::create_named_pipe_w`]
//!   以显式 SDDL DACL + `FILE_FLAG_FIRST_PIPE_INSTANCE`（仅首实例）+
//!   `PIPE_REJECT_REMOTE_CLIENTS` 创建；名称被抢占 → 启动失败（拒绝降级）。
//! - **DACL 自检**（[`spawn_server`] 同步执行）：首实例之后必须还能建实例——
//!   显式 DACL 未授服务端自身 GRGW 时后续实例一律 ACCESS_DENIED，服务端在首个
//!   会话结束后永久失聪（真机 2026-11-24 根因）；自检失败即拒绝启动。
//! - **异步引擎 = tokio**（P1-2 红线）：重叠 I/O、取消与超时全部由 tokio
//!   驱动——句柄 Drop 即取消该实例上所有未决 I/O，无手写 CancelIo。
//! - **可靠控制 / 尽力帧分离**：控制消息（握手/格式/健康/心跳/关闭）由会话
//!   写任务即时发送，绝不排队丢弃；帧走 [`FrameQueue`]（有界 + DropOldest +
//!   丢弃计数——背压策略显式可观测，而非无限缓冲）。
//! - **fail-closed**：任何解码违约/身份不符/超时 → ERROR + 断连
//!   （[`session`] 状态机）；服务端从不等待未验证的无限时长。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
};

use crate::control as ctl;
use crate::ffi;
use crate::session::{run_session, SessionOutcome};
use media_core::prelude::FrameEnvelope;

/// 服务端配置（契约 §3 缺省值的显式化；测试可覆盖但不得为 0/无限）。
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// 管道全名（如 `\\.\pipe\shutu-media-ctrl`）。
    pub pipe_name: String,
    /// SDDL DACL（如 `D:P(A;;GRGW;;;<client-sid>)(A;;GRGW;;;<server-sid>)`；
    /// None = 继承默认——仅测试允许）。必须含服务端自身 SID 的 GRGW，否则
    /// 后续实例无法创建、[`spawn_server`] 的自检拒绝启动。
    pub sddl: Option<String>,
    /// 握手总时长上限（契约缺省 10s）。
    pub handshake_timeout: Duration,
    /// 服务端心跳周期（契约缺省 5s）。
    pub heartbeat_interval: Duration,
    /// 客户端静默上限——任意合法控制记录刷新计时（契约缺省 15s）。
    pub idle_timeout: Duration,
    /// 单条记录体读取上限时长（>32MiB 传输窗口；缺省 10s）。
    pub record_read_timeout: Duration,
    /// 客户端控制消息速率上限（每秒令牌，契约缺省 32）。
    pub control_rate_per_sec: u32,
    /// 速率桶容量（契约缺省 64）。
    pub control_burst: u32,
    /// 帧队列帧数上限（DropOldest 触发条件之一）。
    pub frame_queue_frames: usize,
    /// 帧队列字节上限（完整记录字节；DropOldest 触发条件之二）。
    pub frame_queue_bytes: u64,
    /// 管道输出缓冲（字节）。
    pub out_buf: u32,
    /// 管道输入缓冲（字节）。
    pub in_buf: u32,
    /// 并发会话上限（M1-T6 KI-G0-2 多消费者；超出即拒——连接即断）。
    pub max_sessions: usize,
}

impl ServerConfig {
    /// 契约 §3 缺省 + 4 帧 / 32 MiB 队列（与 FrameBuffer 缺省预算一致）。
    #[must_use]
    pub fn with_defaults(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            sddl: None,
            handshake_timeout: Duration::from_secs(10),
            heartbeat_interval: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(15),
            record_read_timeout: Duration::from_secs(10),
            control_rate_per_sec: 32,
            control_burst: 64,
            frame_queue_frames: 4,
            frame_queue_bytes: 32 * 1024 * 1024,
            out_buf: 4 * 1024 * 1024,
            in_buf: 1024 * 1024,
            max_sessions: 4,
        }
    }

    /// 校验：任一上限为 0 即拒绝（fail-fast；「无限」不是合法配置）。
    ///
    /// # Errors
    /// 空管道名 / 零值时长 / 零速率 / 零缓冲。
    pub fn validate(&self) -> Result<(), String> {
        if self.pipe_name.is_empty() {
            return Err("pipe_name is empty".into());
        }
        let zero = zero_dur(self.handshake_timeout, "handshake_timeout")
            .or_else(|| zero_dur(self.heartbeat_interval, "heartbeat_interval"))
            .or_else(|| zero_dur(self.idle_timeout, "idle_timeout"))
            .or_else(|| zero_dur(self.record_read_timeout, "record_read_timeout"))
            .or_else(|| {
                (self.control_rate_per_sec == 0).then(|| "control_rate_per_sec is zero".to_string())
            })
            .or_else(|| (self.control_burst == 0).then(|| "control_burst is zero".to_string()))
            .or_else(|| {
                (self.frame_queue_frames == 0).then(|| "frame_queue_frames is zero".to_string())
            })
            .or_else(|| {
                (self.frame_queue_bytes == 0).then(|| "frame_queue_bytes is zero".to_string())
            })
            .or_else(|| (self.out_buf == 0).then(|| "out_buf is zero".to_string()))
            .or_else(|| (self.in_buf == 0).then(|| "in_buf is zero".to_string()));
        if let Some(msg) = zero {
            return Err(msg);
        }
        if self.max_sessions == 0 {
            return Err("max_sessions is zero".into());
        }
        Ok(())
    }

    /// 首实例 open_mode：DUPLEX + OVERLAPPED（tokio 必需）+ FIRST_PIPE_INSTANCE（S3）。
    const fn first_instance_open_mode() -> u32 {
        ffi::FIRST_PIPE_INSTANCE | ffi::OVERLAPPED | PIPE_ACCESS_DUPLEX
    }

    /// 后续实例 open_mode：不再携带 FIRST 标志。
    const fn next_instance_open_mode() -> u32 {
        ffi::OVERLAPPED | PIPE_ACCESS_DUPLEX
    }

    /// pipe_mode：字节流 + REJECT_REMOTE_CLIENTS（S3）。
    const fn pipe_mode() -> u32 {
        PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS
    }
}

fn zero_dur(d: Duration, name: &str) -> Option<String> {
    if d.is_zero() {
        Some(format!("{name} is zero"))
    } else {
        None
    }
}

/// 服务端指标（原子计数；[`MetricsSnapshot`] 为对外快照）。
#[derive(Debug, Default)]
pub struct ServerMetrics {
    delivered_total: AtomicU64,
    dropped_total: AtomicU64,
    sessions_total: AtomicU64,
    rejected_total: AtomicU64,
    /// 当前活跃会话数（M1-T6 多会话：fetch_add/fetch_sub 维护）。
    active_sessions: AtomicU64,
    /// 段3s 服务端写耗时累计（ns；PERF_PLAN v1.1 §4.4，仅记录）。
    frame_write_ns_total: AtomicU64,
    /// 段3s 样本数（= 实际写出帧数）。
    frame_writes: AtomicU64,
    /// 段3s 单帧最大写耗时（ns）。
    frame_write_ns_max: AtomicU64,
}

impl ServerMetrics {
    /// 一致性快照（各字段独立读取；供 HEALTH 与 perf 采样）。
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            delivered_total: self.delivered_total.load(Ordering::Relaxed),
            dropped_total: self.dropped_total.load(Ordering::Relaxed),
            sessions_total: self.sessions_total.load(Ordering::Relaxed),
            rejected_total: self.rejected_total.load(Ordering::Relaxed),
            active_sessions: self.active_sessions.load(Ordering::Relaxed),
            frame_write_ns_total: self.frame_write_ns_total.load(Ordering::Relaxed),
            frame_writes: self.frame_writes.load(Ordering::Relaxed),
            frame_write_ns_max: self.frame_write_ns_max.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn record_delivered(&self, n: u64) {
        self.delivered_total.fetch_add(n, Ordering::Relaxed);
    }

    /// 段3s 服务端写耗时样本（ns；会话写任务调用，无锁原子累加）。
    pub(crate) fn record_frame_write(&self, ns: u64) {
        self.frame_write_ns_total.fetch_add(ns, Ordering::Relaxed);
        self.frame_writes.fetch_add(1, Ordering::Relaxed);
        self.frame_write_ns_max.fetch_max(ns, Ordering::Relaxed);
    }

    fn record_dropped(&self, n: u64) {
        self.dropped_total.fetch_add(n, Ordering::Relaxed);
    }

    fn record_session_started(&self) {
        self.sessions_total.fetch_add(1, Ordering::Relaxed);
        self.active_sessions.fetch_add(1, Ordering::SeqCst);
    }

    fn record_session_ended(&self, rejected: bool) {
        if self.active_sessions.fetch_sub(1, Ordering::SeqCst) == 0 {
            // 多退（防御：会话结束只可能配对 started；0 意味着调用序违约）。
            self.active_sessions.store(0, Ordering::SeqCst);
        }
        if rejected {
            self.rejected_total.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// 指标快照（值类型；HEALTH 消息的原始输入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MetricsSnapshot {
    pub delivered_total: u64,
    pub dropped_total: u64,
    pub sessions_total: u64,
    pub rejected_total: u64,
    pub active_sessions: u64,
    /// 段3s 服务端写耗时累计（ns；仅记录，TH-14 归因用）。
    pub frame_write_ns_total: u64,
    /// 段3s 样本数。
    pub frame_writes: u64,
    /// 段3s 单帧最大写耗时（ns）。
    pub frame_write_ns_max: u64,
}

/// 帧入队结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueOutcome {
    /// 入队后队列内帧数。
    pub backlog_frames: usize,
    /// 本次入队逐出的帧数（0 = 无丢弃）。
    pub evicted: u64,
}

/// 帧入队失败（fail-closed；不计入队列）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushFrameError {
    /// 编码/封装校验失败（几何非法、payload 不绑定、超上限）。
    Encode(ctl::ControlError),
    /// 代际回退或同代 seq 重放/回退（生产者违约——永不上线）。
    StaleFrame {
        /// 队内记录的最新 (generation, seq)。
        last: (u64, u64),
        /// 被拒帧的 (generation, seq)。
        got: (u64, u64),
    },
}

/// 有界帧队列：帧数 + 字节双上限，超限 DropOldest（最旧优先逐出）。
///
/// - 记账单位 = **完整记录字节**（8B 记录头 + 96B envelope + payload）。
/// - 刚入队帧永不被逐出（逐出只作用于历史帧）；单帧本身超字节上限时
///   接受但记账超额——帧上限由 `MAX_FRAME_PAYLOAD`(32 MiB) 在编码层兜底。
/// - 控制消息**不经过**本队列（可靠通道分离）。
#[derive(Debug)]
pub(crate) struct FrameQueue {
    inner: Mutex<FrameQueueInner>,
    ready: Notify,
    max_frames: usize,
    max_bytes: u64,
}

#[derive(Debug, Default)]
struct FrameQueueInner {
    records: VecDeque<Arc<[u8]>>,
    bytes: u64,
    /// 已入队的最大 (generation, seq) 锚（生产者单调性检查）。
    last: Option<(u64, u64)>,
}

impl FrameQueue {
    #[must_use]
    pub(crate) fn new(max_frames: usize, max_bytes: u64) -> Self {
        Self {
            inner: Mutex::new(FrameQueueInner::default()),
            ready: Notify::new(),
            max_frames,
            max_bytes,
        }
    }

    /// 队内水位（HEALTH 的 backlog 输入）。
    pub(crate) fn levels(&self) -> (usize, u64) {
        let inner = Self::lock(&self.inner);
        (inner.records.len(), inner.bytes)
    }

    /// 编码并入队（单队列视图；队列级测试用——生产路径走
    /// [`PipeServerHandle::push_frame`] 的「编码一次、扇出入队」）。
    ///
    /// # Errors
    /// [`PushFrameError::Encode`] / [`PushFrameError::StaleFrame`]。
    #[cfg(test)]
    pub(crate) fn push(
        &self,
        envelope: &FrameEnvelope,
        payload: &[u8],
        metrics: &ServerMetrics,
    ) -> Result<QueueOutcome, PushFrameError> {
        let record = Self::encode(envelope, payload)?;
        self.push_encoded((envelope.generation, envelope.seq), record, metrics)
    }

    /// 编码一帧（校验在此完成；失败时尚未改动任何状态）。
    fn encode(envelope: &FrameEnvelope, payload: &[u8]) -> Result<Arc<[u8]>, PushFrameError> {
        let mut record = Vec::with_capacity(ctl::limit::RECORD_HEADER_LEN + 96 + payload.len());
        ctl::encode_frame(envelope, payload, &mut record).map_err(PushFrameError::Encode)?;
        Ok(Arc::from(record.as_slice()))
    }

    /// 入队一个**已编码**记录（广播扇出用：同一 `Arc` 发给每个会话队列，
    /// 不再在注册表锁内做逐会话的整帧编码拷贝）。
    ///
    /// # Errors
    /// [`PushFrameError::StaleFrame`]。
    pub(crate) fn push_encoded(
        &self,
        key: (u64, u64),
        record: Arc<[u8]>,
        metrics: &ServerMetrics,
    ) -> Result<QueueOutcome, PushFrameError> {
        let mut inner = Self::lock(&self.inner);
        if let Some(last) = inner.last {
            let stale = key.0 < last.0 || (key.0 == last.0 && key.1 <= last.1);
            if stale {
                return Err(PushFrameError::StaleFrame { last, got: key });
            }
        }
        let record_len = record.len() as u64;
        let mut evicted: u64 = 0;
        inner.records.push_back(record);
        inner.bytes += record_len;
        while (inner.records.len() > self.max_frames || inner.bytes > self.max_bytes)
            && inner.records.len() > 1
        {
            if let Some(front) = inner.records.pop_front() {
                inner.bytes = inner.bytes.saturating_sub(front.len() as u64);
                evicted += 1;
            } else {
                break;
            }
        }
        inner.last = Some(key);
        let backlog = inner.records.len();
        drop(inner);
        if evicted > 0 {
            metrics.record_dropped(evicted);
        }
        self.ready.notify_one();
        Ok(QueueOutcome {
            backlog_frames: backlog,
            evicted,
        })
    }

    /// 取走队首帧；空则等待（会话写任务专用）。
    pub(crate) async fn pop(&self) -> Arc<[u8]> {
        loop {
            let notified = self.ready.notified();
            {
                let mut inner = Self::lock(&self.inner);
                if let Some(front) = inner.records.pop_front() {
                    inner.bytes = inner.bytes.saturating_sub(front.len() as u64);
                    return front;
                }
            }
            notified.await;
        }
    }

    fn lock(inner: &Mutex<FrameQueueInner>) -> std::sync::MutexGuard<'_, FrameQueueInner> {
        inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 服务端共享状态（accept 循环 / 会话任务 / 句柄之间的唯一耦合面）。
pub(crate) struct ServerShared {
    pub(crate) config: ServerConfig,
    pub(crate) metrics: ServerMetrics,
    /// 活跃会话的独立帧队列注册表（M1-T6 KI-G0-2）：每会话一条
    /// DropOldest 队列，`push_frame` 广播式入队每一队列——帧语义从
    /// 「竞争消费」改为「每会话独立完整流」。注册/注销只在会话任务
    /// 内（握手成功后注册、收尾注销），持锁为微秒级快照。
    pub(crate) sessions: Mutex<Vec<Arc<FrameQueue>>>,
    /// 全局帧单调锚 (generation, seq)（生产者违约检查；跨会话统一）。
    pub(crate) last_frame_key: Mutex<Option<(u64, u64)>>,
    pub(crate) format: Mutex<Option<ctl::FormatAnnounce>>,
    /// 请求写任务立即发送 HEALTH / 重读格式槽。
    pub(crate) health_requested: Notify,
    /// 优雅停止槽（Some = 原因已定）。
    pub(crate) shutdown: Mutex<Option<ctl::ShutdownReason>>,
    pub(crate) shutdown_notify: Notify,
    pub(crate) started_at: Instant,
}

impl ServerShared {
    /// HEALTH backlog 输入：所有会话队列水位之和。
    pub(crate) fn backlog_frames(&self) -> usize {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.iter().map(|q| q.levels().0).sum()
    }

    /// 清掉注册表里已无其他持有者的队列（只剩注册表自己那份 `Arc`）。
    ///
    /// 会话任务在「注册队列」与「注销队列」之间 panic 时，死队列会永远留在
    /// 注册表里（持续收到广播、虚增 HEALTH 的 backlog）——由 [`SessionEndGuard`]
    /// 在每个会话收尾时调用。
    fn reap_orphan_queues(&self) {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.retain(|queue| Arc::strong_count(queue) > 1);
    }
}

/// 会话收尾守卫（代码审查 2026-11-24）：无论会话任务如何结束——正常返回或
/// panic 展开——活跃会话计数都恰好递减一次。此前计数在 `run_session(...).await`
/// **之后**才递减，任务一旦 panic，`max_sessions` 的名额就被永久占用（四次之后
/// 所有新连接都被当作超限拒绝），且其队列留在注册表里。
struct SessionEndGuard {
    shared: Arc<ServerShared>,
    rejected: bool,
}

impl Drop for SessionEndGuard {
    fn drop(&mut self) {
        self.shared.metrics.record_session_ended(self.rejected);
        self.shared.reap_orphan_queues();
    }
}

impl ServerShared {
    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }
}

/// 服务端句柄（图侧/测试持有；Clone 共享底层状态）。
#[derive(Clone)]
pub struct PipeServerHandle {
    shared: Arc<ServerShared>,
}

impl PipeServerHandle {
    /// 设置/更新格式（格式变化即时通告当前会话）。
    pub fn set_format(&self, format: ctl::FormatAnnounce) {
        *Self::lock(&self.shared.format) = Some(format);
        self.shared.health_requested.notify_one();
    }

    /// 请求立即发送 HEALTH。
    pub fn request_health(&self) {
        self.shared.health_requested.notify_one();
    }

    /// 当前已注册扇出队列的会话数（握手完成并注册后才计入；
    /// `metrics().active_sessions` 在 accept 时即递增，早于注册）。
    #[must_use]
    pub fn registered_sessions(&self) -> usize {
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    /// 压入一帧（完整 payload；envelope 已含几何与 seq/generation）。
    ///
    /// 广播语义（M1-T6 KI-G0-2）：帧入队**每一个**活跃会话的独立队列；
    /// `evicted` 为各队列 DropOldest 之和。无会话时帧按实时语义直接计入
    /// `dropped_total`（不为未来会话缓存陈旧帧）。单调锚跨会话全局。
    ///
    /// # Errors
    /// [`PushFrameError`]。
    pub fn push_frame(
        &self,
        envelope: &FrameEnvelope,
        payload: &[u8],
    ) -> Result<QueueOutcome, PushFrameError> {
        // 编码（含输入校验）先于一切状态变更：失败的帧既不移动单调锚，也不
        // 入队（代码审查 2026-11-24——此前坏载荷也会把锚推过去，生产者用同一
        // (generation, seq) 重推合法载荷会被误判为 StaleFrame）。
        let record = FrameQueue::encode(envelope, payload)?;
        let key = (envelope.generation, envelope.seq);
        {
            // 全局单调检查（先于扇出——生产者违约与消费者无关）。
            let mut last = Self::lock(&self.shared.last_frame_key);
            if let Some(prev) = *last {
                let stale = envelope.generation < prev.0
                    || (envelope.generation == prev.0 && envelope.seq <= prev.1);
                if stale {
                    return Err(PushFrameError::StaleFrame {
                        last: prev,
                        got: key,
                    });
                }
            }
            *last = Some(key);
        }
        // 注册表锁只做一次短快照；扇出（每队列一次入队）在锁外进行，不阻塞
        // 握手注册/注销与 HEALTH 的 backlog 读取。快照之后才注销的队列会收到
        // 这一帧但无人读取——有界且无害。
        let queues: Vec<Arc<FrameQueue>> = self
            .shared
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if queues.is_empty() {
            self.shared.metrics.record_dropped(1);
            return Ok(QueueOutcome {
                backlog_frames: 0,
                evicted: 0,
            });
        }
        let mut total_evicted: u64 = 0;
        let mut backlog = 0;
        for queue in &queues {
            let outcome = queue.push_encoded(key, Arc::clone(&record), &self.shared.metrics)?;
            total_evicted += outcome.evicted;
            backlog = backlog.max(outcome.backlog_frames);
        }
        Ok(QueueOutcome {
            backlog_frames: backlog,
            evicted: total_evicted,
        })
    }

    /// 指标快照。
    #[must_use]
    pub fn metrics(&self) -> MetricsSnapshot {
        self.shared.metrics.snapshot()
    }

    /// 优雅停止（当前会话将收到 SHUTDOWN 记录；accept 循环随后退出）。
    pub async fn shutdown(&self, reason: ctl::ShutdownReason) {
        *Self::lock(&self.shared.shutdown) = Some(reason);
        self.shared.shutdown_notify.notify_waiters();
        self.shared.health_requested.notify_one();
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 启动服务端（accept 循环任务 + 句柄）。须在 tokio 运行时内调用。
///
/// 启动即完成两项**同步**检查，失败直接返回、不进入后台任务（后台失败会被
/// 调用方的「等首会话」循环掩盖成一句不相干的超时——真机 2026-11-24 实证）：
/// - 首实例以 `FILE_FLAG_FIRST_PIPE_INSTANCE` 创建：名称已被占用（S3 抢占）
///   即拒绝启动，不得降级；
/// - DACL 自检 [`probe_next_instance`]。
///
/// # Errors
/// 配置非法 / 名称被占用 / DACL 自检失败 / 运行时无 IO driver。
pub fn spawn_server(
    config: ServerConfig,
) -> Result<
    (
        PipeServerHandle,
        tokio::task::JoinHandle<Result<(), String>>,
    ),
    String,
> {
    config
        .validate()
        .map_err(|e| format!("invalid config: {e}"))?;
    let first = create_pipe_instance(&config, ServerConfig::first_instance_open_mode())
        .map_err(|e| match e.code {
            ERROR_ACCESS_DENIED => format!(
                "pipe name '{}' is already in use — refusing to start (first-instance check, ADR-012 S3)",
                config.pipe_name
            ),
            _ => format!("CreateNamedPipeW(first instance): {e}"),
        })
        .and_then(|handle| {
            ffi::pipe_handle_to_tokio_server(handle).map_err(|e| format!("tokio register: {e}"))
        })?;
    probe_next_instance(&config)?;
    let shared = Arc::new(ServerShared {
        config,
        metrics: ServerMetrics::default(),
        sessions: Mutex::new(Vec::new()),
        last_frame_key: Mutex::new(None),
        format: Mutex::new(None),
        health_requested: Notify::new(),
        shutdown: Mutex::new(None),
        shutdown_notify: Notify::new(),
        started_at: Instant::now(),
    });
    let join = tokio::spawn(accept_loop(shared.clone(), first));
    Ok((PipeServerHandle { shared }, join))
}

/// accept 循环 create/connect 连续失败时的退避：初值与上限（持续失败时日志
/// 速率 ≤0.5 行/s，而不是固定 100ms 的风暴）。
const INITIAL_RETRY_DELAY: Duration = Duration::from_millis(100);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Win32 `ERROR_ACCESS_DENIED`。
const ERROR_ACCESS_DENIED: u32 = 5;

/// 创建一个管道实例的原始句柄（首实例 / 后续实例 / 启动自检共用）。
fn create_pipe_instance(
    cfg: &ServerConfig,
    open_mode: u32,
) -> Result<std::os::windows::io::OwnedHandle, ffi::FfiError> {
    ffi::create_named_pipe_w(
        &cfg.pipe_name,
        open_mode,
        ServerConfig::pipe_mode(),
        PIPE_UNLIMITED_INSTANCES, // 名称级实例上限；活跃会话数由 max_sessions 限制
        cfg.out_buf,
        cfg.in_buf,
        cfg.sddl.as_deref(),
    )
}

/// 启动自检：在配置的 DACL 下，服务端必须能创建「首实例之后的实例」。
///
/// 显式保护 DACL（`D:P`）只授客户端身份时，后续实例的 CreateNamedPipeW 对
/// 服务端自身返回 ACCESS_DENIED（真机 2026-11-24 实测）。内核按新实例句柄申请的
/// **完整**权限校验（PIPE_ACCESS_DUPLEX ⇒ GENERIC_READ|GENERIC_WRITE），所以
/// 服务端自身 SID 需要 `GRGW`——其中已含 FILE_CREATE_PIPE_INSTANCE（0x4），
/// 而仅授 0x4 **不够**（见 `server_ace_with_create_instance_bit_alone_is_not_enough`；
/// 充分性见 `protected_dacl_with_server_ace_serves_session_churn`）。
///
/// 探针走**独立的探针管道名 + 同一份 SDDL**（DACL 与管道名无关，访问检查结果
/// 相同），而不是在真实管道上「建一个再丢」：后者的微秒级窗口会被正处于
/// 重连循环的客户端撞上（集成测试 perf_scenarios 实测约 1/8——客户端连上随即
/// 被关闭的实例，写 HELLO 得 ERROR_NO_DATA 后退出）。探针句柄在函数内全部关闭。
fn probe_next_instance(cfg: &ServerConfig) -> Result<(), String> {
    let probe = ServerConfig {
        pipe_name: format!("{}-selfcheck-{}", cfg.pipe_name, std::process::id()),
        ..cfg.clone()
    };
    let first = create_pipe_instance(&probe, ServerConfig::first_instance_open_mode())
        .map_err(|e| format!("pipe DACL self-check failed: cannot create probe pipe ({e})"))?;
    let second = create_pipe_instance(&probe, ServerConfig::next_instance_open_mode());
    drop(first);
    match second {
        Ok(handle) => {
            drop(handle);
            Ok(())
        }
        Err(e) => Err(format!(
            "pipe DACL self-check failed: this server cannot create a second instance of '{}' ({e}). \
             With an explicit --sddl, grant the server's own SID GENERIC_READ|GENERIC_WRITE \
             (SDDL GRGW; it carries FILE_CREATE_PIPE_INSTANCE 0x4 — that bit alone is not enough). \
             Otherwise no client can connect once the first session ends.",
            cfg.pipe_name
        )),
    }
}

/// 下一监听实例（非 FIRST）。create/register 的瞬时失败按退避重试且原因显形；
/// shutdown 期间返回 `None`。（确定性的配置错误已由 [`spawn_server`] 的同步
/// 自检拦截，这里只剩运行期故障。）
async fn next_listener(
    shared: &Arc<ServerShared>,
    retry_delay: &mut Duration,
) -> Option<tokio::net::windows::named_pipe::NamedPipeServer> {
    loop {
        if shared.is_shutdown() {
            return None;
        }
        let created = create_pipe_instance(&shared.config, ServerConfig::next_instance_open_mode())
            .map_err(|e| format!("CreateNamedPipeW: {e}"))
            .and_then(|handle| {
                ffi::pipe_handle_to_tokio_server(handle).map_err(|e| format!("tokio register: {e}"))
            });
        match created {
            Ok(server) => return Some(server),
            Err(e) => {
                if shared.is_shutdown() {
                    return None;
                }
                eprintln!(
                    "[device-bridge] accept: next instance failed: {e} — retry in {}ms",
                    retry_delay.as_millis()
                );
                tokio::time::sleep(*retry_delay).await;
                *retry_delay = (*retry_delay * 2).min(MAX_RETRY_DELAY);
            }
        }
    }
}

/// accept 循环：等连接 → 派生会话 → 下一实例。
///
/// 多会话（M1-T6 KI-G0-2）：每个连接派生独立会话任务，帧经各自队列
/// 广播；活跃数超 [`ServerConfig::max_sessions`] 的多余连接立即关闭
/// （未握手通道无法携带 ERROR 语义，以「连接即断」呈现；重试由客户端负责）。
async fn accept_loop(
    shared: Arc<ServerShared>,
    mut server: tokio::net::windows::named_pipe::NamedPipeServer,
) -> Result<(), String> {
    let mut retry_delay = INITIAL_RETRY_DELAY;
    loop {
        // 等待客户端连接（shutdown 可中断等待；drop 句柄即取消未决 connect）
        let connected = tokio::select! {
            r = server.connect() => Some(r),
            _ = wait_shutdown(&shared) => None,
        };
        let Some(result) = connected else {
            drop(server);
            return Ok(());
        };
        match result {
            Ok(()) => {
                retry_delay = INITIAL_RETRY_DELAY;

                // 会话上限（M1-T6 KI-G0-2 多消费者；默认 4）：超限即拒绝
                // （连接即断——未握手通道无法携带 ERROR 语义；重试由客户端负责）。
                let over_cap = shared.metrics.active_sessions.load(Ordering::SeqCst)
                    >= u64::try_from(shared.config.max_sessions).unwrap_or(u64::MAX);
                if over_cap {
                    shared
                        .metrics
                        .rejected_total
                        .fetch_add(1, Ordering::Relaxed);
                } else {
                    shared.metrics.record_session_started();
                    let session_shared = shared.clone();
                    tokio::spawn(async move {
                        // 守卫先建立：run_session panic 展开时 Drop 仍会执行。
                        let mut guard = SessionEndGuard {
                            shared: session_shared.clone(),
                            rejected: false,
                        };
                        let outcome = run_session(server, session_shared.clone()).await;
                        guard.rejected = matches!(outcome, SessionOutcome::ProtocolViolation(_));
                        match outcome {
                            SessionOutcome::Graceful => {}
                            SessionOutcome::ProtocolViolation(err)
                            | SessionOutcome::IoError(err) => {
                                eprintln!("[device-bridge] session ended: {err}");
                            }
                        }
                        drop(guard);
                    });
                }
            }
            Err(e) => {
                if shared.is_shutdown() {
                    drop(server);
                    return Ok(());
                }
                // connect 瞬时失败不退场——丢弃该句柄、退避后重建。
                eprintln!(
                    "[device-bridge] accept: connect failed: {e} — recreate in {}ms",
                    retry_delay.as_millis()
                );
                drop(server);
                tokio::time::sleep(retry_delay).await;
                retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);
            }
        }

        // 下一监听实例（旧句柄在此被替换/丢弃）
        let Some(next) = next_listener(&shared, &mut retry_delay).await else {
            return Ok(());
        };
        server = next;
    }
}

/// 等待 shutdown 置位（notified 注册先于槽检查——避免唤醒丢失）。
async fn wait_shutdown(shared: &ServerShared) {
    let notified = shared.shutdown_notify.notified();
    if shared.is_shutdown() {
        return;
    }
    notified.await;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::ClientOptions;

    use super::*;
    use crate::control as ctl;
    use ctl::limit::RECORD_HEADER_LEN;

    /// 对照 B（修正版）：并发客户端 + 服务端先 connect() 再读。
    #[tokio::test(flavor = "multi_thread")]
    async fn raw_create_with_connect_echo() {
        let name = format!("\\\\.\\pipe\\shutu-raw-min-{}", std::process::id());
        let handle = ffi::create_named_pipe_w(
            &name,
            ffi::OVERLAPPED | 3u32,
            8u32,
            1,
            1024 * 1024,
            1024 * 1024,
            None,
        )
        .unwrap_or_else(|e| panic!("create: {e:?}"));
        let server =
            ffi::pipe_handle_to_tokio_server(handle).unwrap_or_else(|e| panic!("tokio: {e:?}"));

        // 并发：客户端 **立即** 打开并写入（复现 accept 竞态——服务端尚未
        // 发出 ConnectNamedPipe 时客户端已连接+写入）
        let client_task = tokio::spawn(async move {
            for _ in 0..200 {
                match ClientOptions::new().open(&name) {
                    Ok(mut c) => {
                        c.write_all(b"HELLOXYZ")
                            .await
                            .unwrap_or_else(|e| panic!("client write: {e:?}"));
                        return Some(c);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Err(e) => panic!("connect failed: {e}"),
                }
            }
            None
        });

        server
            .connect()
            .await
            .unwrap_or_else(|e| panic!("connect: {e:?}"));
        let mut c = client_task
            .await
            .unwrap_or_else(|e| panic!("client task: {e:?}"))
            .unwrap_or_else(|| panic!("client never opened (poll loop exhausted)"));
        let (mut r, mut w) = tokio::io::split(server);
        let mut buf = [0u8; 8];
        let n = tokio::time::timeout(Duration::from_secs(2), r.read_exact(&mut buf))
            .await
            .unwrap_or_else(|e| panic!("server read timed out: {e:?}"))
            .unwrap_or_else(|e| panic!("server read failed: {e}"));
        assert_eq!(n, buf.len());
        assert_eq!(&buf, b"HELLOXYZ");

        // 反方向：服务端写 → 客户端读（tokio 双向都要通）
        w.write_all(b"WORLDABCD")
            .await
            .unwrap_or_else(|e| panic!("server write: {e:?}"));
        let mut back = [0u8; 9];
        let n = tokio::time::timeout(Duration::from_secs(2), c.read_exact(&mut back))
            .await
            .unwrap_or_else(|e| panic!("client read timed out: {e:?}"))
            .unwrap_or_else(|e| panic!("client read failed: {e}"));
        assert_eq!(n, back.len());
        assert_eq!(&back, b"WORLDABCD");
    }

    /// 缩短时限的测试配置（fail-closed 行为不变，测试提速）。
    fn test_config(name: &str) -> ServerConfig {
        ServerConfig {
            handshake_timeout: Duration::from_secs(2),
            heartbeat_interval: Duration::from_millis(200),
            idle_timeout: Duration::from_millis(500),
            record_read_timeout: Duration::from_secs(2),
            control_rate_per_sec: 32,
            control_burst: 4,
            frame_queue_frames: 4,
            frame_queue_bytes: 1024 * 1024,
            out_buf: 1024 * 1024,
            in_buf: 1024 * 1024,
            ..ServerConfig::with_defaults(name)
        }
    }

    /// 连接测试客户端（服务端 accept 循环尚未就绪时重试 NotFound）。
    async fn test_connect(name: &str) -> tokio::net::windows::named_pipe::NamedPipeClient {
        for _ in 0..200 {
            match ClientOptions::new().open(name) {
                Ok(c) => return c,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => panic!("connect failed: {e}"),
            }
        }
        panic!("pipe never appeared: {name}");
    }

    /// 测试用自有记录类型（WireMessage 借用自身，不便于跨 await 持有）。
    #[derive(Debug, Clone, PartialEq)]
    enum TestRecord {
        Control(ctl::ControlMessage),
        Frame {
            envelope: media_core::prelude::FrameEnvelope,
            payload: Vec<u8>,
        },
    }

    /// 读一条记录（头 + 体 → TestRecord）。
    async fn read_wire(pipe: &mut tokio::net::windows::named_pipe::NamedPipeClient) -> TestRecord {
        let mut header = [0u8; RECORD_HEADER_LEN];
        pipe.read_exact(&mut header)
            .await
            .unwrap_or_else(|e| panic!("read header: {e:?}"));
        let header =
            ctl::decode_record_header(&header).unwrap_or_else(|e| panic!("decode header: {e:?}"));
        let mut body = vec![0u8; header.body_len as usize];
        pipe.read_exact(&mut body)
            .await
            .unwrap_or_else(|e| panic!("read body: {e:?}"));
        let mut full = Vec::with_capacity(RECORD_HEADER_LEN + body.len());
        full.extend_from_slice(&header.encode());
        full.extend_from_slice(&body);
        match ctl::decode_record(&full).unwrap_or_else(|e| panic!("decode record: {e:?}")) {
            ctl::WireMessage::Control(c) => TestRecord::Control(c),
            ctl::WireMessage::Frame(f) => TestRecord::Frame {
                envelope: f.envelope,
                payload: f.payload.to_vec(),
            },
        }
    }

    /// 合法 HELLO 记录字节。
    fn hello_record(pid: u32, nonce: u64) -> Vec<u8> {
        let mut out = Vec::new();
        ctl::encode_control(
            &ctl::ControlMessage::Hello(ctl::Hello {
                proto_ver: ctl::PROTOCOL_VERSION,
                client_pid: pid,
                session_id: 1,
                client_nonce: nonce,
                track_id: 1,
            }),
            &mut out,
        )
        .unwrap_or_else(|e| panic!("encode hello: {e:?}"));
        out
    }

    /// 完成握手三步（正确回显 challenge）。
    async fn do_handshake(pipe: &mut tokio::net::windows::named_pipe::NamedPipeClient) -> [u8; 32] {
        pipe.write_all(&hello_record(std::process::id(), 0x1234_5678))
            .await
            .unwrap_or_else(|e| panic!("send hello: {e:?}"));
        let challenge = match read_wire(pipe).await {
            TestRecord::Control(ctl::ControlMessage::HelloAck(ack)) => ack.challenge,
            other => panic!("expected HELLO_ACK, got {other:?}"),
        };
        let mut out = Vec::new();
        ctl::encode_control(
            &ctl::ControlMessage::HandshakeConfirm(ctl::HandshakeConfirm {
                client_nonce: 0x1234_5678,
                challenge_echo: challenge,
            }),
            &mut out,
        )
        .unwrap_or_else(|e| panic!("encode confirm: {e:?}"));
        pipe.write_all(&out)
            .await
            .unwrap_or_else(|e| panic!("send confirm: {e:?}"));
        challenge
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn handshake_serving_announces_format_and_health() {
        let name = format!("\\\\.\\pipe\\shutu-t4-basic-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let fa = ctl::FormatAnnounce {
            format: media_core::prelude::EnvelopePixelFormat::Nv12,
            width: 1280,
            height: 720,
            fps_milli: 30_000,
            graph_version: 1,
            max_frame_bytes: 1_382_400,
        };
        handle.set_format(fa);

        let mut pipe = test_connect(&name).await;
        let challenge = do_handshake(&mut pipe).await;
        assert_ne!(challenge, [0u8; 32], "challenge 必须非零");

        // 握手成功 → FORMAT_ANNOUNCE + HEALTH(Serving)
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::FormatAnnounce(got)) => {
                assert_eq!(got, fa);
            }
            other => panic!("expected FORMAT_ANNOUNCE, got {other:?}"),
        }
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Health(h)) => {
                assert_eq!(h.state, ctl::HealthState::Serving);
            }
            other => panic!("expected HEALTH, got {other:?}"),
        }

        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn handshake_timeout_fails_closed() {
        let name = format!("\\\\.\\pipe\\shutu-t4-hto-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        // 不发 HELLO —— 2s 握手预算内服务端必须断连
        let start = std::time::Instant::now();
        let mut buf = [0u8; 8];
        let r = pipe.read_exact(&mut buf).await;
        assert!(r.is_err(), "服务端应在握手超时后断连");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "断连须在握手预算附近而非无限等待"
        );
        assert_eq!(handle.metrics().rejected_total, 1);
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn challenge_mismatch_rejected() {
        let name = format!("\\\\.\\pipe\\shutu-t4-chal-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        pipe.write_all(&hello_record(std::process::id(), 0x1234_5678))
            .await
            .unwrap_or_else(|e| panic!("hello: {e:?}"));
        let challenge = match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::HelloAck(a)) => a.challenge,
            other => panic!("expected HELLO_ACK, got {other:?}"),
        };
        // 错误回显
        let mut out = Vec::new();
        ctl::encode_control(
            &ctl::ControlMessage::HandshakeConfirm(ctl::HandshakeConfirm {
                client_nonce: 0x1234_5678,
                challenge_echo: [0u8; 32].map(|_| challenge[0] ^ 0xFF),
            }),
            &mut out,
        )
        .unwrap_or_else(|e| panic!("encode confirm: {e:?}"));
        pipe.write_all(&out)
            .await
            .unwrap_or_else(|e| panic!("confirm: {e:?}"));
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Error(e)) => {
                assert_eq!(e.code, ctl::err_code::CHALLENGE_MISMATCH);
            }
            other => panic!("expected ERROR, got {other:?}"),
        }
        // 断连
        let mut buf = [0u8; 8];
        assert!(pipe.read_exact(&mut buf).await.is_err(), "ERROR 后必须断连");
        assert_eq!(handle.metrics().rejected_total, 1);
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn hello_pid_mismatch_rejected() {
        let name = format!("\\\\.\\pipe\\shutu-t4-pid-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        // 谎报 PID（S3 交叉核验：HELLO.pid 必须等于管道对端真实 PID）
        pipe.write_all(&hello_record(999_999, 0x1234_5678))
            .await
            .unwrap_or_else(|e| panic!("hello: {e:?}"));
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Error(e)) => {
                assert_eq!(e.code, ctl::err_code::IDENTITY_MISMATCH);
            }
            other => panic!("expected ERROR, got {other:?}"),
        }
        let mut buf = [0u8; 8];
        assert!(pipe.read_exact(&mut buf).await.is_err());
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn frame_pump_delivers_with_full_payload() {
        let name = format!("\\\\.\\pipe\\shutu-t4-pump-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        do_handshake(&mut pipe).await;
        // 消费初始 FA/HEALTH（未设格式 → 仅 HEALTH）
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Health(h)) => {
                assert_eq!(h.state, ctl::HealthState::Serving);
            }
            other => panic!("expected HEALTH, got {other:?}"),
        }

        // 压 3 帧（NV12 4x4 最小合法 payload = w*h*3/2 = 24B）
        for seq in 1..=3u64 {
            let env = media_core::prelude::FrameEnvelope {
                seq,
                generation: 1,
                pts_ns: seq * 33_333_333,
                duration_ns: 33_333_333,
                graph_version: 1,
                format: media_core::prelude::EnvelopePixelFormat::Nv12,
                width: 4,
                height: 4,
                planes: [
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 0,
                    },
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 16,
                    },
                    media_core::prelude::PlaneLayout::ZERO,
                    media_core::prelude::PlaneLayout::ZERO,
                ],
                payload_len: 24,
            };
            let payload: Vec<u8> = (0..24).map(|i| (i * seq as u8).wrapping_add(1)).collect();
            let outcome = handle
                .push_frame(&env, &payload)
                .unwrap_or_else(|e| panic!("push frame: {e:?}"));
            assert_eq!(outcome.evicted, 0);
        }

        // 客户端读 3 帧：完整记录（96B envelope + 24B payload），逐字节验证
        for seq in 1..=3u64 {
            match read_wire(&mut pipe).await {
                TestRecord::Frame { envelope, payload } => {
                    assert_eq!(envelope.seq, seq);
                    assert_eq!(envelope.generation, 1);
                    assert_eq!(payload.len(), 24, "payload 必须完整（禁止只验头部）");
                    let expected: Vec<u8> =
                        (0..24).map(|i| (i * seq as u8).wrapping_add(1)).collect();
                    assert_eq!(payload, &expected[..]);
                }
                other => panic!("expected FRAME {seq}, got {other:?}"),
            }
        }
        assert_eq!(handle.metrics().delivered_total, 3);
        assert_eq!(handle.metrics().dropped_total, 0);

        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn queue_overflow_drop_oldest_counts() {
        // DropOldest 语义已由 `frame_queue_drop_oldest_semantics` 确定性覆盖；
        // e2e 版受 OS 管道缓冲（1 MiB）吸收影响无法稳定构造溢出，故本测试
        // 验证「队列上限下的端到端顺序 + 计数」这一可稳定断言的子集。
        let name = format!("\\\\.\\pipe\\shutu-t4-drop-{}", std::process::id());
        let cfg = ServerConfig {
            frame_queue_frames: 2,
            ..test_config(&name)
        };
        let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        do_handshake(&mut pipe).await;
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
            other => panic!("expected HEALTH, got {other:?}"),
        }

        let env_of = |seq: u64| media_core::prelude::FrameEnvelope {
            seq,
            generation: 1,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Bgra,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 16,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 64,
        };
        for seq in 1..=4u64 {
            let payload: Vec<u8> = (0..64)
                .map(|i| (i * seq as u8).wrapping_add(seq as u8))
                .collect();
            handle
                .push_frame(&env_of(seq), &payload)
                .unwrap_or_else(|e| panic!("push: {e:?}"));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        // 端到端顺序断言：客户端收到的帧 seq 严格递增（无论中间是否丢帧）
        let mut got_seqs = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_millis(2000);
        while got_seqs.len() < 4 && std::time::Instant::now() < deadline {
            let msg = tokio::time::timeout(Duration::from_millis(400), read_wire(&mut pipe)).await;
            let Ok(msg) = msg else { break };
            match msg {
                TestRecord::Frame { envelope, payload } => {
                    assert_eq!(payload.len(), 64);
                    got_seqs.push(envelope.seq);
                }
                TestRecord::Control(_) => {}
            }
        }
        assert!(
            got_seqs.windows(2).all(|w| w[0] < w[1]),
            "送达 seq 必须单调: {got_seqs:?}"
        );
        assert!(!got_seqs.is_empty(), "至少应送达一帧");
        assert_eq!(
            handle.metrics().delivered_total,
            got_seqs.len() as u64,
            "delivered_total 必须与实际送达一致"
        );

        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn stale_frame_push_rejected() {
        let name = format!("\\\\.\\pipe\\shutu-t4-stale-{}", std::process::id());
        let (handle, _join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let env_of = |seq: u64, gen: u64| media_core::prelude::FrameEnvelope {
            seq,
            generation: gen,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Bgra,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 16,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 64,
        };
        let payload = [0u8; 64];
        handle
            .push_frame(&env_of(1, 1), &payload)
            .unwrap_or_else(|e| panic!("first: {e:?}"));
        handle
            .push_frame(&env_of(2, 1), &payload)
            .unwrap_or_else(|e| panic!("second: {e:?}"));
        // 同代 seq 重放（2 → 2）
        let err = match handle.push_frame(&env_of(2, 1), &payload) {
            Err(e) => e,
            Ok(_) => panic!("replay 应被拒绝"),
        };
        assert!(matches!(err, PushFrameError::StaleFrame { .. }));
        // 同代 seq 回退（2 → 1）
        let err = match handle.push_frame(&env_of(1, 1), &payload) {
            Err(e) => e,
            Ok(_) => panic!("seq 回退应被拒绝"),
        };
        assert!(matches!(err, PushFrameError::StaleFrame { .. }));
        // 代际回退（gen 1 → 0）
        let err = match handle.push_frame(&env_of(9, 0), &payload) {
            Err(e) => e,
            Ok(_) => panic!("gen 回退应被拒绝"),
        };
        assert!(matches!(err, PushFrameError::StaleFrame { .. }));
        // 代际前进允许 seq 重新计数
        handle
            .push_frame(&env_of(1, 2), &payload)
            .unwrap_or_else(|e| panic!("new gen: {e:?}"));
        handle.shutdown(ctl::ShutdownReason::Normal).await;
    }

    /// FrameQueue DropOldest 确定性单元测试（e2e 版受 OS 管道缓冲吸收影响，
    /// 队列水位语义在此层断言：逐出最旧、计数入账、pop 顺序保留最新）。
    #[test]
    fn frame_queue_drop_oldest_semantics() {
        let queue = FrameQueue::new(2, 1024 * 1024);
        let metrics = ServerMetrics::default();
        let env_of = |seq: u64| media_core::prelude::FrameEnvelope {
            seq,
            generation: 1,
            pts_ns: seq * 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Bgra,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 16,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 64,
        };
        let payload = [0u8; 64];
        // push 1：无逐出
        let o = queue
            .push(&env_of(1), &payload, &metrics)
            .unwrap_or_else(|e| panic!("push1: {e:?}"));
        assert_eq!((o.backlog_frames, o.evicted), (1, 0));
        // push 2：到达上限
        let o = queue
            .push(&env_of(2), &payload, &metrics)
            .unwrap_or_else(|e| panic!("push2: {e:?}"));
        assert_eq!((o.backlog_frames, o.evicted), (2, 0));
        // push 3：逐出 seq1
        let o = queue
            .push(&env_of(3), &payload, &metrics)
            .unwrap_or_else(|e| panic!("push3: {e:?}"));
        assert_eq!((o.backlog_frames, o.evicted), (2, 1));
        // push 4：逐出 seq2
        let o = queue
            .push(&env_of(4), &payload, &metrics)
            .unwrap_or_else(|e| panic!("push4: {e:?}"));
        assert_eq!((o.backlog_frames, o.evicted), (2, 1));
        // dropped_total = 2
        assert_eq!(metrics.snapshot().dropped_total, 2);
        // 水位
        let (frames, bytes) = queue.levels();
        assert_eq!(frames, 2);
        assert_eq!(bytes, 2 * (ctl::limit::RECORD_HEADER_LEN + 96 + 64) as u64);
        // pop 顺序 = seq3, seq4（最旧已丢；envelope 解码后断言 seq）
        use tokio::runtime::Runtime;
        let rt = Runtime::new().unwrap_or_else(|e| panic!("rt: {e:?}"));
        rt.block_on(async {
            for expect_seq in [3u64, 4u64] {
                let rec = queue.pop().await;
                let msg = ctl::decode_record(&rec).unwrap_or_else(|e| panic!("decode: {e:?}"));
                match msg {
                    ctl::WireMessage::Frame(f) => assert_eq!(f.envelope.seq, expect_seq),
                    other => panic!("expected frame, got {other:?}"),
                }
            }
        });
    }

    #[tokio::test]
    async fn shutdown_sends_record_then_closes() {
        let name = format!("\\\\.\\pipe\\shutu-t4-shdn-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        do_handshake(&mut pipe).await;
        // 先 drain 初始 HEALTH
        let _ = tokio::time::timeout(Duration::from_millis(500), read_wire(&mut pipe)).await;
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Shutdown(s)) => {
                assert_eq!(s.reason, ctl::ShutdownReason::Normal);
            }
            other => panic!("expected SHUTDOWN, got {other:?}"),
        }
        // SHUTDOWN 后服务端关闭连接：后续读取必然以 EOF 终止，不得再有数据
        let mut buf = [0u8; 8];
        match tokio::time::timeout(Duration::from_millis(1000), pipe.read_exact(&mut buf)).await {
            Err(_) => panic!("SHUTDOWN 后连接未在 1s 内关闭"),
            Ok(Ok(n)) => panic!("SHUTDOWN 后仍有 {n} 字节后续数据"),
            Ok(Err(e)) => assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof, "应以 EOF 关闭"),
        }
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
        assert_eq!(handle.metrics().active_sessions, 0);
    }

    #[tokio::test]
    async fn idle_timeout_in_serving_fails_closed() {
        let name = format!("\\\\.\\pipe\\shutu-t4-idle-{}", std::process::id());
        let cfg = ServerConfig {
            idle_timeout: Duration::from_millis(300),
            ..test_config(&name)
        };
        let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        do_handshake(&mut pipe).await;
        // 握手后静默（不心跳）——500ms 内必须被断连
        let start = std::time::Instant::now();
        let mut buf = [0u8; 8];
        // 写任务会先发 HEARTBEAT——全部读完直到 EOF
        loop {
            let n = pipe
                .read(&mut buf)
                .await
                .unwrap_or_else(|e| panic!("read heartbeat: {e:?}"));
            if n == 0 {
                break;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "空闲断连必须及时: {:?}",
            start.elapsed()
        );
        assert_eq!(handle.metrics().rejected_total, 1);
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn heartbeat_sent_periodically() {
        let name = format!("\\\\.\\pipe\\shutu-t4-hb-{}", std::process::id());
        let cfg = ServerConfig {
            heartbeat_interval: Duration::from_millis(100),
            ..test_config(&name)
        };
        let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        do_handshake(&mut pipe).await;
        // 首条为初始 HEALTH；随后应在 ~200ms 内见到 HEARTBEAT
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
            other => panic!("expected HEALTH, got {other:?}"),
        }
        let got = tokio::time::timeout(Duration::from_millis(1500), async {
            loop {
                match read_wire(&mut pipe).await {
                    TestRecord::Control(ctl::ControlMessage::Heartbeat(hb)) => return hb,
                    TestRecord::Control(_) => continue,
                    TestRecord::Frame { .. } => continue,
                }
            }
        })
        .await
        .unwrap_or_else(|e| panic!("no heartbeat within 1.5s: {e:?}"));
        assert_eq!(got.counter, 1);
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn format_change_announced_mid_session() {
        let name = format!("\\\\.\\pipe\\shutu-t4-fmt-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe = test_connect(&name).await;
        do_handshake(&mut pipe).await;
        match read_wire(&mut pipe).await {
            TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
            other => panic!("expected HEALTH, got {other:?}"),
        }
        let fa = ctl::FormatAnnounce {
            format: media_core::prelude::EnvelopePixelFormat::Bgra,
            width: 1920,
            height: 1080,
            fps_milli: 30_000,
            graph_version: 2,
            max_frame_bytes: 8_294_400,
        };
        handle.set_format(fa);
        match tokio::time::timeout(Duration::from_secs(2), read_wire(&mut pipe))
            .await
            .unwrap_or_else(|e| panic!("FA timeout: {e:?}"))
        {
            TestRecord::Control(ctl::ControlMessage::FormatAnnounce(got)) => {
                assert_eq!(got, fa);
            }
            other => panic!("expected FORMAT_ANNOUNCE, got {other:?}"),
        }
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    #[tokio::test]
    async fn config_validation_rejects_zero() {
        let mut cfg = test_config("x");
        cfg.idle_timeout = Duration::ZERO;
        assert!(cfg.validate().is_err());
        cfg = test_config("x");
        cfg.frame_queue_frames = 0;
        assert!(cfg.validate().is_err());
        cfg = test_config("x");
        cfg.pipe_name = String::new();
        assert!(cfg.validate().is_err());
        cfg = test_config("x");
        cfg.max_sessions = 0;
        assert!(cfg.validate().is_err());
    }

    /// KI-G0-2 单元级证明（M1-T6 多会话扇出）：两个客户端同时握手并消费，
    /// 同一批帧双方都完整收到（广播语义，非竞争消费），delivered 按
    /// 「每会话每帧一条」计账。
    #[tokio::test(flavor = "multi_thread")]
    async fn two_sessions_both_receive_frames() {
        let name = format!("\\\\.\\pipe\\shutu-t6-dual-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe_a = test_connect(&name).await;
        do_handshake(&mut pipe_a).await;
        let mut pipe_b = test_connect(&name).await;
        do_handshake(&mut pipe_b).await;
        // 双方各消费初始 HEALTH
        for pipe in [&mut pipe_a, &mut pipe_b] {
            match read_wire(pipe).await {
                TestRecord::Control(ctl::ControlMessage::Health(_)) => {}
                other => panic!("expected HEALTH, got {other:?}"),
            }
        }
        assert_eq!(handle.metrics().active_sessions, 2);

        // 压 3 帧（NV12 4x4）
        for seq in 1..=3u64 {
            let env = media_core::prelude::FrameEnvelope {
                seq,
                generation: 1,
                pts_ns: seq * 33_333_333,
                duration_ns: 33_333_333,
                graph_version: 1,
                format: media_core::prelude::EnvelopePixelFormat::Nv12,
                width: 4,
                height: 4,
                planes: [
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 0,
                    },
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 16,
                    },
                    media_core::prelude::PlaneLayout::ZERO,
                    media_core::prelude::PlaneLayout::ZERO,
                ],
                payload_len: 24,
            };
            let payload: Vec<u8> = (0..24).map(|i| (i * seq as u8).wrapping_add(1)).collect();
            handle
                .push_frame(&env, &payload)
                .unwrap_or_else(|e| panic!("push {seq}: {e:?}"));
        }

        // 双方都必须完整收到 3 帧（广播，非轮流分配）
        for pipe in [&mut pipe_a, &mut pipe_b] {
            for seq in 1..=3u64 {
                match read_wire(pipe).await {
                    TestRecord::Frame { envelope, payload } => {
                        assert_eq!(envelope.seq, seq, "每会话独立序号流");
                        assert_eq!(payload.len(), 24);
                    }
                    TestRecord::Control(_) => {} // 其他控制消息（HEARTBEAT 等）跳过
                }
            }
        }
        assert_eq!(
            handle.metrics().delivered_total,
            6,
            "delivered = 每会话每帧一条（3 帧 × 2 会话）"
        );
        assert_eq!(handle.metrics().dropped_total, 0);

        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    /// 会话死亡（对端断开）后服务端必须能再次接受新连接。
    ///
    /// 真机事故回归（2026-11-24 trace 取证）：41108 唯一会话 10:39:04 死亡
    /// （相机应用自动暂停 → Frame Server 停源实例 → 服务端 write failed）
    /// 之后监听随之消失，后续客户端 29 分钟 err=2（ERROR_FILE_NOT_FOUND）。
    /// 旧实现未覆盖「会话死亡 → 再接受」路径。
    #[tokio::test(flavor = "multi_thread")]
    async fn reaccepts_new_client_after_session_ends() {
        let name = format!("\\\\.\\pipe\\shutu-t6-reaccept-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));

        let small_frame = |seq: u64| -> (media_core::prelude::FrameEnvelope, Vec<u8>) {
            let env = media_core::prelude::FrameEnvelope {
                seq,
                generation: 1,
                pts_ns: seq * 33_333_333,
                duration_ns: 33_333_333,
                graph_version: 1,
                format: media_core::prelude::EnvelopePixelFormat::Nv12,
                width: 4,
                height: 4,
                planes: [
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 0,
                    },
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 16,
                    },
                    media_core::prelude::PlaneLayout::ZERO,
                    media_core::prelude::PlaneLayout::ZERO,
                ],
                payload_len: 24,
            };
            (env, vec![seq as u8; 24])
        };

        // 会话 A：握手 → 收 1 帧 → 硬断开（等价于相机应用暂停杀会话）
        {
            let mut pipe_a = test_connect(&name).await;
            do_handshake(&mut pipe_a).await;
            loop {
                match read_wire(&mut pipe_a).await {
                    TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
                    TestRecord::Control(_) => {}
                    TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
                }
            }
            let (env, payload) = small_frame(1);
            handle
                .push_frame(&env, &payload)
                .unwrap_or_else(|e| panic!("push A: {e:?}"));
            loop {
                match read_wire(&mut pipe_a).await {
                    TestRecord::Frame { envelope, payload } => {
                        assert_eq!(envelope.seq, 1);
                        assert_eq!(payload.len(), 24);
                        break;
                    }
                    TestRecord::Control(_) => {}
                }
            }
            // drop = 管道句柄关闭（服务端 write 将失败）
        }

        // 等服务端会话任务收尾归零
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while handle.metrics().active_sessions != 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "会话 A 未在 2s 内结束"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // 会话 B：必须能重新连接（真机此处持续 err=2 = 监听已死）
        let mut pipe_b = test_connect(&name).await;
        do_handshake(&mut pipe_b).await;
        loop {
            match read_wire(&mut pipe_b).await {
                TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
                TestRecord::Control(_) => {}
                TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
            }
        }
        let (env, payload) = small_frame(2);
        handle
            .push_frame(&env, &payload)
            .unwrap_or_else(|e| panic!("push B: {e:?}"));
        loop {
            match read_wire(&mut pipe_b).await {
                TestRecord::Frame { envelope, payload } => {
                    assert_eq!(envelope.seq, 2, "新会话必须收到新帧");
                    assert_eq!(payload.len(), 24);
                    break;
                }
                TestRecord::Control(_) => {}
            }
        }

        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    /// 启动自检（真机 2026-11-24 根因）：显式保护 DACL 若未授予服务端自身
    /// FILE_CREATE_PIPE_INSTANCE，首实例之后的实例一律 ACCESS_DENIED——服务端在
    /// 首个会话结束后永久失聪（11-17 与 11-24 两次客户端 err=2 风暴同源）。
    /// `spawn_server` 必须**同步**拒绝启动并给出可操作错误：错误若经 JoinHandle
    /// 异步浮现，bin 的「等首会话」循环会把它变成一句不相干的超时（真机实证）。
    ///
    /// DACL 只授 LocalService：任何以普通用户/提升管理员/SYSTEM 运行的测试进程
    /// 令牌都不在其中（负向结果与运行身份无关）。
    #[tokio::test(flavor = "multi_thread")]
    async fn startup_fails_fast_when_dacl_lacks_server_create_instance() {
        let name = format!("\\\\.\\pipe\\shutu-t6-dacl-neg-{}", std::process::id());
        let mut cfg = test_config(&name);
        cfg.sddl = Some("D:P(A;;GA;;;LS)".to_string()); // 仅客户端身份，无服务端自身
        let msg = match spawn_server(cfg) {
            Ok(_) => panic!("DACL 缺服务端 ACE 时不得成功启动"),
            Err(m) => m,
        };
        assert!(
            msg.contains("FILE_CREATE_PIPE_INSTANCE"),
            "错误须指明缺的权限位: {msg}"
        );
    }

    /// S3 抢占防护回归：同名服务端已在监听时，第二个 `spawn_server` 必须同步
    /// 拒绝（FIRST_PIPE_INSTANCE → ACCESS_DENIED），不得降级为连接既有实例，
    /// 也不得在后台无限重试成「看似在跑」。
    #[tokio::test(flavor = "multi_thread")]
    async fn startup_refuses_when_pipe_name_is_already_in_use() {
        let name = format!("\\\\.\\pipe\\shutu-t6-squat-{}", std::process::id());
        let (first, join_first) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("first: {e:?}"));
        let msg = match spawn_server(test_config(&name)) {
            Ok(_) => panic!("同名第二服务端不得启动"),
            Err(m) => m,
        };
        assert!(
            msg.contains("already in use"),
            "错误须指明名称已被占用: {msg}"
        );
        first.shutdown(ctl::ShutdownReason::Normal).await;
        join_first
            .await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    /// 补正的充分性：DACL = 客户端身份（LocalService）+ **服务端自身 SID 的 GRGW**。
    /// 此配置下后续实例必须可建，会话 A 结束后会话 B 必须可接入——即 ADR-012 S2
    /// 「仅授客户端身份」的 DACL 需要补上服务端自身这一条。
    #[tokio::test(flavor = "multi_thread")]
    async fn protected_dacl_with_server_ace_serves_session_churn() {
        let name = format!("\\\\.\\pipe\\shutu-t6-dacl-pos-{}", std::process::id());
        let sid = ffi::process_sid_string(std::process::id())
            .unwrap_or_else(|e| panic!("own sid: {e:?}"));
        let mut cfg = test_config(&name);
        cfg.sddl = Some(format!("D:P(A;;GA;;;LS)(A;;GRGW;;;{sid})"));
        let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));

        // 会话 A：握手 → 收初始 HEALTH → 断开
        let mut pipe_a = test_connect(&name).await;
        do_handshake(&mut pipe_a).await;
        loop {
            match read_wire(&mut pipe_a).await {
                TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
                TestRecord::Control(_) => {}
                TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
            }
        }
        drop(pipe_a);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while handle.metrics().active_sessions != 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "会话 A 未在 2s 内结束"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // 会话 B：后续实例可建 ⇒ 可再次接入
        let mut pipe_b = test_connect(&name).await;
        do_handshake(&mut pipe_b).await;
        loop {
            match read_wire(&mut pipe_b).await {
                TestRecord::Control(ctl::ControlMessage::Health(_)) => break,
                TestRecord::Control(_) => {}
                TestRecord::Frame { .. } => panic!("帧先于 HEALTH"),
            }
        }

        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    /// OS 行为固化（真机 2026-11-24 纠错）：服务端自身**仅**得 `0x4`
    /// （FILE_CREATE_PIPE_INSTANCE）**不够**——创建后续实例时内核按该句柄申请的
    /// 完整权限（PIPE_ACCESS_DUPLEX ⇒ FILE_GENERIC_READ|FILE_GENERIC_WRITE）校验。
    /// 服务端自身需要 GRGW（其中已含 0x4）。此前「0x4 单条 ACE 即足够」的单元
    /// 结论是假阳性（同 SID 的另一条读写 ACE 补齐了其余位），被真机自检推翻。
    #[tokio::test(flavor = "multi_thread")]
    async fn server_ace_with_create_instance_bit_alone_is_not_enough() {
        let name = format!("\\\\.\\pipe\\shutu-t6-dacl-4only-{}", std::process::id());
        let sid = ffi::process_sid_string(std::process::id())
            .unwrap_or_else(|e| panic!("own sid: {e:?}"));
        let mut cfg = test_config(&name);
        cfg.sddl = Some(format!("D:P(A;;GA;;;LS)(A;;0x4;;;{sid})"));
        let msg = match spawn_server(cfg) {
            Ok(_) => panic!("仅 0x4 的服务端 ACE 不应通过自检（与真机结果矛盾）"),
            Err(m) => m,
        };
        assert!(
            msg.contains("FILE_CREATE_PIPE_INSTANCE"),
            "错误须指明权限位: {msg}"
        );
    }

    /// 编码失败（输入违约）不得推进全局单调锚（代码审查发现 2026-11-24）：
    /// 生产者推一帧坏载荷得到 `Encode` 后，用同一 (generation, seq) 重推合法
    /// 载荷必须被接受，而不是因锚已前移被误判为 `StaleFrame`——没有任何会话
    /// 收到过那一帧，锚没有理由移动。
    #[tokio::test(flavor = "multi_thread")]
    async fn encode_failure_does_not_advance_the_monotonic_anchor() {
        let name = format!("\\\\.\\pipe\\shutu-t6-anchor-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));

        let frame = |seq: u64| -> FrameEnvelope {
            FrameEnvelope {
                seq,
                generation: 1,
                pts_ns: seq * 33_333_333,
                duration_ns: 33_333_333,
                graph_version: 1,
                format: media_core::prelude::EnvelopePixelFormat::Nv12,
                width: 4,
                height: 4,
                planes: [
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 0,
                    },
                    media_core::prelude::PlaneLayout {
                        stride: 4,
                        offset: 16,
                    },
                    media_core::prelude::PlaneLayout::ZERO,
                    media_core::prelude::PlaneLayout::ZERO,
                ],
                payload_len: 24,
            }
        };
        let payload = [0x5Au8; 24];

        handle
            .push_frame(&frame(1), &payload)
            .unwrap_or_else(|e| panic!("push seq1: {e:?}"));
        let bad = match handle.push_frame(&frame(2), &payload[..payload.len() - 1]) {
            Err(e) => e,
            Ok(_) => panic!("载荷长度不符必须报 Encode"),
        };
        assert!(matches!(bad, PushFrameError::Encode(_)), "{bad:?}");
        handle
            .push_frame(&frame(2), &payload)
            .unwrap_or_else(|e| panic!("同一 (gen,seq) 的合法重推被拒: {e:?}"));

        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    /// 孤儿队列回收（代码审查 2026-11-24）：注册表里只剩自己那份 `Arc` 的队列
    /// 必须被清掉；仍被会话持有的队列必须保留。
    #[tokio::test(flavor = "multi_thread")]
    async fn reap_removes_only_orphan_queues() {
        let name = format!("\\\\.\\pipe\\shutu-t6-reap-{}", std::process::id());
        let (handle, join) =
            spawn_server(test_config(&name)).unwrap_or_else(|e| panic!("spawn: {e:?}"));

        let live = Arc::new(FrameQueue::new(4, 1024));
        {
            let mut sessions = handle
                .shared
                .sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            sessions.push(live.clone());
            sessions.push(Arc::new(FrameQueue::new(4, 1024))); // 孤儿：无其他持有者
        }
        assert_eq!(handle.registered_sessions(), 2);

        handle.shared.reap_orphan_queues();

        assert_eq!(
            handle.registered_sessions(),
            1,
            "孤儿队列被清、存活队列保留"
        );
        {
            let remaining = handle
                .shared
                .sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert!(Arc::ptr_eq(&remaining[0], &live));
        }
        // 测试夹具清理：移除人为放入的队列再关停。
        handle
            .shared
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }

    /// 超过 max_sessions 的多余连接被立即拒绝（EOF），既有会话不受影响。
    #[tokio::test(flavor = "multi_thread")]
    async fn max_sessions_rejects_excess() {
        let name = format!("\\\\.\\pipe\\shutu-t6-cap-{}", std::process::id());
        let cfg = ServerConfig {
            max_sessions: 1,
            ..test_config(&name)
        };
        let (handle, join) = spawn_server(cfg).unwrap_or_else(|e| panic!("spawn: {e:?}"));
        let mut pipe_a = test_connect(&name).await;
        do_handshake(&mut pipe_a).await;
        // 第二个客户端：连接 → 超上限 → 立即 EOF
        let mut pipe_b = test_connect(&name).await;
        let mut buf = [0u8; 8];
        let r = tokio::time::timeout(Duration::from_millis(1500), pipe_b.read(&mut buf)).await;
        match r {
            Ok(Ok(0)) | Ok(Err(_)) => {} // EOF 或断连错误都算拒绝
            Ok(Ok(n)) => panic!("超上限连接不应收到数据（收到 {n} 字节）"),
            Err(_) => panic!("超上限连接未在 1.5s 内被拒绝"),
        }
        assert_eq!(handle.metrics().rejected_total, 1);
        // 既有会话仍可正常收帧
        let env = media_core::prelude::FrameEnvelope {
            seq: 1,
            generation: 1,
            pts_ns: 33_333_333,
            duration_ns: 33_333_333,
            graph_version: 1,
            format: media_core::prelude::EnvelopePixelFormat::Nv12,
            width: 4,
            height: 4,
            planes: [
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 0,
                },
                media_core::prelude::PlaneLayout {
                    stride: 4,
                    offset: 16,
                },
                media_core::prelude::PlaneLayout::ZERO,
                media_core::prelude::PlaneLayout::ZERO,
            ],
            payload_len: 24,
        };
        handle
            .push_frame(&env, &[0u8; 24])
            .unwrap_or_else(|e| panic!("push: {e:?}"));
        // drain 控制消息直到收到该帧
        let deadline = std::time::Instant::now() + Duration::from_millis(1500);
        let mut got_frame = false;
        while !got_frame && std::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(300), read_wire(&mut pipe_a)).await {
                Ok(TestRecord::Frame { envelope, .. }) => {
                    assert_eq!(envelope.seq, 1);
                    got_frame = true;
                }
                Ok(TestRecord::Control(_)) => {}
                Err(_) => break,
            }
        }
        assert!(got_frame, "既有会话必须继续收帧");
        handle.shutdown(ctl::ShutdownReason::Normal).await;
        join.await
            .unwrap_or_else(|e| panic!("join: {e:?}"))
            .unwrap_or_else(|e| panic!("accept loop ok: {e:?}"));
    }
}
