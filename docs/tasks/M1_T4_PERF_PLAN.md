# M1-T4 P1-3 性能达标阈值与计时方法（先于测量提交）

> 本文件在**任何性能测量之前**定义达标标准与计时方法（任务文档 §6 纪律：
> 不得在看到结果后修改标准）。测量脚本与结果必须可追溯到本文件的编号
> 阈值（TH-xx）。如需修订，必须先变更本文件并说明理由（变更记录见文末）。

## 1. 矩阵与场景

四组合（全部执行，双进程 pipe-server.exe / pipe-client.exe，真实字节数 payload，
确定性图案 `(seq & 0xFF)` 逐字节填充）：

| 编号 | 格式 | 分辨率 | 帧率 | 理论速率（十进制 MB/s，不含 IPC 开销） |
|---|---|---|---|---|
| C1 | NV12 | 1280×720 | 30 | 41.5 |
| C2 | NV12 | 1920×1080 | 30 | 93.3 |
| C3 | BGRA | 1280×720 | 30 | 110.6 |
| C4 | BGRA | 1920×1080 | 30 | 248.8 |

行为场景（Release 执行，双进程）：

- S-RECONNECT：服务端代际 1 推帧 → 关停 → **同代际重连**（旧代帧必须
  全部拒绝）→ 代际 2 推帧（恢复投递）。
- S-BACKPRESSURE：慢消费者（客户端每帧人为延迟 50ms）+ 生产 30fps →
  观察服务端 DropOldest 背压与两端有界收尾。

## 2. 计时与采样方法

- **端到端时延**：`arrival_qpc - pts_qpc`（两端同钟 QueryPerformanceCounter；
  服务端在推送前取 pts，客户端在回调入口取 arrival）。p50/p95/p99 取
  最近序百分位。
- **采样窗口**：客户端 `--skip-first N`（默认 60 帧 = 2s 预热）之后的
  连续帧序列；窗口时长 = 首帧到达与末帧到达 QPC 差；窗口吞吐 =
  窗口字节数 ÷ 窗口时长；消费者 FPS = 窗口帧数 ÷ 窗口时长。
- **CPU 增量**：两端进程 `GetProcessTimes` 差值（user+kernel，ms），
  从「会话建立后 / 连接完成」采样点到「收尾打印 JSON 前」。
  注意：客户端 CPU 含**全载荷逐字节保真校验**成本（比传输本身更重），
  该数字是「含校验的接收进程成本」，如实记录、不作为传输层成本引用。
- **内存**：`GetProcessMemoryInfo` 的 WorkingSet/PagefileUsage 与
  PeakWorkingSet/PeakPagefileUsage（收尾快照）。
- **队列积压峰值**：以服务端 `dropped_total`（DropOldest 丢弃数）与
  `delivered_total` 表征；队列深度峰值不直接采样（无观测面），如实注明。
- **环境记录**：Windows Build（`ver`/注册表）、CPU 型号、构建模式
  （debug/release）、采样时长、预热帧数，写入 perf.json 元数据。
- 每组合运行时长：`--frames 240`（8s @30fps）+ 预热 60 帧不在窗口内。

## 3. 达标阈值（正式判定依据）

### 3.1 完整性硬条件（debug/release 均不得违反）

- TH-01：`corrupt_total == 0`（全载荷逐字节图案校验）。
- TH-02：`invalid_total == 0`（矩阵运行；seq/generation 重放为零）。
- TH-03：几何核验违例 == 0（PixelFormat、stride、offset 与 FormatAnnounce
  一致）。
- TH-04：pts 回退次数 == 0（单调不回退）。
- TH-05：客户端 `received_total == 服务端 pushed frames` 且
  `dropped_total == 0`（稳态无积压丢弃）。

### 3.2 传输达标（**Release 为判定依据**；四组合全部满足才可 GO）

- TH-06：窗口吞吐 ≥ 理论速率 × 0.95（C1 ≥ 39.4、C2 ≥ 88.6、
  C3 ≥ 105.1、C4 ≥ 236.4 MB/s）。
- TH-07：消费者 FPS ≥ 29.7（理论 30 的 99%）。
- TH-08：端到端时延 p50 ≤ 5 ms、p95 ≤ 15 ms、p99 ≤ 33.3 ms（一个帧间隔）。

### 3.3 场景达标（Release）

- TH-09（S-RECONNECT）：同代重连后旧代帧 100% 拒绝（`invalid_total` ==
  旧代帧数，投递数不增）；代际 2 恢复投递（delivered 增至目标）。
- TH-10（S-BACKPRESSURE）：服务端 `dropped_total > 0`（DropOldest 生效）、
  客户端存活且有界收尾（corrupt == 0）、两端退出码 0。

### 3.4 记录而不判定

- TH-11：CPU 增量与内存峰值如实记录（NFR 基线数据，M1 无产品预算）。
- TH-12：Debug 矩阵全部记录，不作为判定依据（预期可能不达标——Debug
  的分配/校验成本不在传输层判定面内）；Debug 不达标不构成 HOLD 理由。

### 3.5 判定输出

- `PIPE_CARRIER=GO`：3.1 + 3.2（Release）+ 3.3 全部满足。
- `PIPE_CARRIER=HOLD`：数据不完整、测试条件不满足或关键安全测试未完成。
- `PIPE_CARRIER=NO_GO`：Release 实测证明 Named Pipe 不满足 TH-06/07/08。
- 边界：M1-T4 结论仅覆盖 Rust 双进程管道路径，不代表 MediaSource /
  Frame Server 通过（M1-T5 设备消费端验证要求保留）。

## 变更记录

- 2026-11-14（M1-T4 T8 开工时创建）：初版，先于任何测量提交。
