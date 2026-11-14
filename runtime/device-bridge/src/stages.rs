//! 分段计时样本收集（PERF_PLAN v1.1 §4.4；ADR-013 选项乙复评）。
//!
//! 线程模型：
//! - 客户端三段（段3c 管道读 / 段4 解码 / 段6 回调）样本收集 confined 于
//!   接收任务单线程；`SharedStageSamples` 供 bin 在 run 结束（含 abort
//!   收回路径）后读取——锁内无 await，临界区为向量 push（ns 级）。
//! - 服务端段 1/2（生成/填充、编码+入队）于推送循环单线程本地向量；
//!   段 3s（服务端写）于会话写任务内原子累加（total/count/max，无锁）。
//!
//! 判定语义：分段样本用于**归因与勾稽**（TH-14），达标判定仍以端到端
//! TH-08R/TH-08E 为准（PERF_PLAN v1.1 §4.3/§4.6）。插桩开销每帧 µs 级，
//! 相对 ms 级被测量可忽略。

use std::sync::{Arc, Mutex};

/// 客户端侧分段样本（ns；仅帧记录计入——心跳/格式通告不污染分位）。
#[derive(Debug, Default)]
pub struct StageSamples {
    /// 段3c：体 `read_exact` 起点 → 体 `read_exact` 完成（字节流消费窗口；
    /// 头读取等待含生产者节拍间隙，不计入——v1.1.1 方法修正）。
    read_io_ns: Vec<u64>,
    /// 段4：体读取完成 → 记录解码完成（分配 + 拼接 + 校验解码 + 重放锚）。
    decode_ns: Vec<u64>,
    /// 段6：到达点（arrival QPC）→ `on_frame` 返回（含段5 图案校验）。
    callback_ns: Vec<u64>,
}

/// 共享句柄（bin 持有副本，run 任务写入；abort 路径样本不丢失）。
pub type SharedStageSamples = Arc<Mutex<StageSamples>>;

impl StageSamples {
    /// 新建共享句柄。
    pub fn shared() -> SharedStageSamples {
        Arc::new(Mutex::new(Self::default()))
    }

    /// 锁定辅助（毒锁穿透——与仓库既有纪律一致）。
    pub fn with_lock<T>(handle: &SharedStageSamples, f: impl FnOnce(&mut StageSamples) -> T) -> T {
        let mut g = handle.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g)
    }

    /// 记录段3c 样本。
    pub fn record_read_io(&mut self, ns: u64) {
        self.read_io_ns.push(ns);
    }

    /// 记录段4 样本。
    pub fn record_decode(&mut self, ns: u64) {
        self.decode_ns.push(ns);
    }

    /// 记录段6 样本。
    pub fn record_callback(&mut self, ns: u64) {
        self.callback_ns.push(ns);
    }

    /// 段3c 分位（p50, p95, p99，ms）。
    pub fn read_io_percentiles_ms(&self) -> (f64, f64, f64) {
        (
            percentile_ms(&self.read_io_ns, 0.50),
            percentile_ms(&self.read_io_ns, 0.95),
            percentile_ms(&self.read_io_ns, 0.99),
        )
    }

    /// 段4 分位（p50, p95, p99，ms）。
    pub fn decode_percentiles_ms(&self) -> (f64, f64, f64) {
        (
            percentile_ms(&self.decode_ns, 0.50),
            percentile_ms(&self.decode_ns, 0.95),
            percentile_ms(&self.decode_ns, 0.99),
        )
    }

    /// 段6 分位（p50, p95, p99，ms）。
    pub fn callback_percentiles_ms(&self) -> (f64, f64, f64) {
        (
            percentile_ms(&self.callback_ns, 0.50),
            percentile_ms(&self.callback_ns, 0.95),
            percentile_ms(&self.callback_ns, 0.99),
        )
    }

    /// 段3c 样本数（三段样本数恒相等——同帧记录）。
    pub fn sample_count(&self) -> usize {
        self.read_io_ns.len()
    }
}

/// 百分位（ns → ms；最近序——采样窗口内误差远小于阈值）。
pub fn percentile_ms(v: &[u64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let idx = ((s.len() as f64 * p).floor() as usize).min(s.len() - 1);
    s[idx] as f64 / 1_000_000.0
}

/// 时序四分位 p50（ms）：按**到达序**切四段，各段内部分位（TH-13-⑥ 漂移检测）。
/// 返回 [q1, q2, q3, q4]；样本 < 4 时返回 0 填充。
pub fn chronological_quarter_p50_ms(v: &[u64]) -> [f64; 4] {
    let mut out = [0.0_f64; 4];
    if v.len() < 4 {
        return out;
    }
    let n = v.len() / 4;
    for (q, chunk) in v.chunks_exact(n).take(4).enumerate() {
        out[q] = percentile_ms(chunk, 0.50);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{chronological_quarter_p50_ms, percentile_ms, StageSamples};

    /// 空样本分位 = 0（不 panic）。
    #[test]
    fn empty_samples_are_zero() {
        let s = StageSamples::default();
        let (p50, p95, p99) = s.read_io_percentiles_ms();
        assert_eq!((p50, p95, p99), (0.0, 0.0, 0.0));
        assert_eq!(s.sample_count(), 0);
    }

    /// 分位取最近序（floor 索引·0 基）：1..=100 → p50=51、p95=96、p99=100
    /// （与 v1.0 pipe-client 同口径——TH 判定阈值按此口径校准）。
    #[test]
    fn percentiles_follow_nearest_rank() {
        let v: Vec<u64> = (1..=100).map(|x| x * 1_000_000).collect();
        assert_eq!(percentile_ms(&v, 0.50), 51.0);
        assert_eq!(percentile_ms(&v, 0.95), 96.0);
        assert_eq!(percentile_ms(&v, 0.99), 100.0);
    }

    /// 四分位按到达序切分（非排序后切分）。
    #[test]
    fn quarters_split_by_arrival_order() {
        // 到达序：每季 4 个样本，值分别为 10/20/30/40 ms。
        let v: Vec<u64> = [
            10, 10, 10, 10, 20, 20, 20, 20, 30, 30, 30, 30, 40, 40, 40, 40,
        ]
        .iter()
        .map(|ms| ms * 1_000_000)
        .collect();
        let q = chronological_quarter_p50_ms(&v);
        assert_eq!(q, [10.0, 20.0, 30.0, 40.0]);
    }

    /// 样本过少返回 0 填充。
    #[test]
    fn quarters_with_too_few_samples_are_zero() {
        assert_eq!(chronological_quarter_p50_ms(&[1, 2, 3]), [0.0; 4]);
    }

    /// 记录路径：三段样本数一致。
    #[test]
    fn records_land_in_all_three_stages() {
        let h = StageSamples::shared();
        StageSamples::with_lock(&h, |s| {
            s.record_read_io(1);
            s.record_decode(2);
            s.record_callback(3);
        });
        StageSamples::with_lock(&h, |s| {
            assert_eq!(s.sample_count(), 1);
            let (p50, _, _) = s.callback_percentiles_ms();
            assert_eq!(p50, 3.0e-6);
        });
    }
}
