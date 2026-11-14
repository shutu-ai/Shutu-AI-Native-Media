# ADR-013 · P1-3 传输侧判定：管道帧承载大帧时延不达标（NO_GO）与后续承载路径

> **状态**：**Accepted（v1.1·选项乙，2026-11-14 用户 `/goal` 指令确认）**——
> D1/D2 维持；D3 **选项乙**生效（选项甲未选用，留档于 §3 D3）；阈值修订已按
> `docs/tasks/M1_T4_PERF_PLAN.md` v1.1（§4）**先于复测预注册**，复测判定按
> 其 §3.5R 机械执行后回填 §7。原始 `PIPE_CARRIER=NO_GO`（v1.0 口径）保留为
> 历史判定。**仍不得实施** Global Section、共享内存 Ring 或特权 Broker。
> **影响范围**：`runtime/device-bridge/`（已交付实现不动，复评仅叠加测量插桩）、
> M1-T5 数据路径集成（按授权指令 §6 六条件解锁）、`docs/TECH_DEBT.md` P1-3、
> `docs/tasks/M1_T4_PERF_PLAN.md`。
> **修订性质**：v1.1 为 D3 决策落地 + 阈值口径变更（判据与 NFR-03 产品预算
> 对齐评审）；不降低任何安全门槛、完整性、30fps 与有界内存要求。
> **取代**：无（细化 ADR-012 D2/D4 的条件判定结果）。

## 1. 背景

ADR-012 D2 将「Named Pipe 复用为媒体帧承载」定为 **CONDITIONAL_GO**：是否保留以
P1-3 实测为准（NV12/BGRA × 720p30/1080p30 的吞吐、p95/p99 时延、CPU、背压）；
**任一不达标 ⇒ 启动 D4 备选并提交新 ADR**。M1-T4（2026-11-14，T1~T8，commits
`b1af308..52e1fc5`）按先于测量提交的阈值文档 `docs/tasks/M1_T4_PERF_PLAN.md`
（7775c79，TH-01~TH-12）完成真实双进程测量，**TH-08 于 C2/C3/C4 两轮稳定不达标**
，按其 §3.5 判定 `PIPE_CARRIER=NO_GO`。本 ADR 记录失败事实并提出后续路径决策。

## 2. 事实基础

### 2.1 已验证事实（run `G1-20261114-152216-c04d`，perf.json：`artifacts/m1/m1-t4-perf/`）

| # | 事实 | 来源 |
|---|---|---|
| V1 | 完整性硬条件（TH-01~05）四组合 × debug/release × 两轮全部通过：全载荷逐字节保真 corrupt=0、重放拒绝 invalid=0、几何/pts 核验零违例、received==pushed==240 且 dropped=0 | run perf.json；`tools/perf_run.sh` 两轮原始 JSON |
| V2 | 吞吐（TH-06）与满帧率（TH-07）Release 全过：42.06 / 94.60~94.84 / 112.30~112.42 / 252.44~252.67 十进制 MB/s ≥ 0.95×理论；消费者 FPS 30.25~30.33 ≥ 29.7 | run perf.json release_matrix |
| V3 | **TH-08 失败于 C2/C3/C4（Release，两轮一致）**：p50 6.24~7.41ms（C2/C3）与 15.28~16.33ms（C4）> 5ms；C4 p95 18.70~19.03ms > 15ms；p99 ≤ 33.3ms（一个帧间隔）四组合全部满足（4.1/10.0/10.5/21.0ms） | run perf.json th08_fail_detail |
| V4 | 端到端时延与帧尺寸近似线性，隐含单流稳态传输速率 486~543 MB/s，跨组合互证、两轮复现——**传输受限物理现象**（管道字节搬运速率主导），非调度抖动/队列积压（dropped=0 无积压佐证） | run perf.json analysis.transfer_bound_model |
| V5 | 行为场景（Release，各两轮）全过：S-RECONNECT 同代重发 30 帧 100% 拒绝 + 代际 2 恢复投递；S-BACKPRESSURE DropOldest 生效、有界收尾、零损坏 | run perf.json scenarios_release |
| V6 | TH-08 的 p50≤5ms 对 C4（8.29MB/帧）隐含 ≥1.66 GB/s 帧传输要求，超实测介质能力（约 0.5 GB/s）3 倍以上——阈值校准假设与介质物理能力不匹配 | run perf.json analysis.threshold_calibration_note |
| V7 | 控制通道（消息 ≤ 48B 量级）不受 TH-08 影响：握手/心跳/错误路径 p50 ≈ 0.25ms（M1-T4 T5 跨进程冒烟） | run test-results.json cross_process |

### 2.2 未验证假设

| # | 假设 | 处置 |
|---|---|---|
| U1 | 更大管道缓冲/写入合并等调优可否显著提升单流速率（>1 GB/s） | 不假设可行：现实现已用 1MB 缓冲 + tokio 批量写；若用户选择重判阈值前要求调优复测，须先变更 PERF_PLAN 并重跑双轮 |
| U2 | D4 备选（LS broker Global\ section）能否满足同一性能矩阵 | M1-T5 数据路径集成恢复后实测；本 ADR 仅决策路径，不预设达标 |
| U3 | MediaSource 消费侧时延预算（M1-T5 P1-3 消费侧） | M1-T5 保留全部消费端验证要求（任务文档 §7） |

## 3. 决策

### D1 · PIPE_CARRIER 传输侧判定 = NO_GO（Accepted——依既定阈值机械判定）

按 ADR-012 D2 条件与 PERF_PLAN §3.5：TH-08 于 C2/C3/C4 不达标 ⇒ 管道帧承载
**不确认生产可用**（ADR-012「实测达标前不得标记生产可用」生效为永久约束直至
新决策）。**控制通道不受影响**（V7）：HELLO/HEARTBEAT/FORMAT_ANNOUNCE/HEALTH/
SHUTDOWN/ERROR 与身份握手路径继续按 ADR-012 S1-S4 约束运行。

### D2 · M1-T5 数据路径集成 = 暂停（Accepted——任务文档既定约束）

M1_TASKS M1-T5 §9「管道承载不达标 ⇒ 暂停 MediaSource 数据路径集成，禁止静默
回退共享内存 Ring」即刻生效。M1-T5 的 MediaSource 骨架/设备枚举/占位帧降级等
非数据路径工作不受本条阻塞（由其任务文档界定）。

### D3 · 后续承载路径 = 二选一（Proposed，待用户确认后生效）

- **选项甲（推荐）：D4 备选启用评估**——满足 ADR-012 S7 条件①（本判定）②（本
  ADR）；③broker 安装走 SYS_CHANGE + M5 安装器覆盖（未来执行）。即：M1-T5 恢复
  时按 D4 实现 LS broker + `Global\` section 数据面（方向依据 M0-T4 V4：LS 创建/
  用户读可行），管道保留纯控制面。代价：新增最小服务组件（安装面 +1）。
- **选项乙：阈值重判**——若用户认定「p99 ≤ 一个帧间隔（四组合全过）」才是正确
  的实时性判据、p50/p95 为过严校准（V6），则按 PERF_PLAN 变更记录修订 TH-08
  （尺寸感知判据），重判 PIPE_CARRIER=GO 并确认 ADR-012 D2。代价：判据口径变更
  须与 NFR-03/04 对齐评审；若 M1-T5 消费侧实测否定 p99 判据，回到选项甲。

**本 ADR 不预先实现任何备选**（ADR-012 D4 / R-10 同型风险禁令）。

## 4. 挂接项

- `docs/TECH_DEBT.md` P1-3：判定完成（传输侧不达标）；本 ADR 获用户确认后转
  SUPERSEDED（记录保留），M1-T5 消费侧验收要求保留。
- `docs/tasks/M1_T4_PERF_PLAN.md`：判定依据文件，本轮不修改（任务文档 §6 纪律）；
  选项乙的修订走其文末变更记录。
- M1-T8（G1 汇总）：PIPE_CARRIER=NO_GO 与本 ADR 状态纳入 G1 判定输入。

## 5. 对基线的影响与变更控制

- 基线文件零改动。ADR-012 D2 的 CONDITIONAL_GO 状态由本 ADR D1 落地为「未达标」；
  基线 §5.1 的承载策略表述仍以 ADR-012 §5 修订记录为准（基线升级仍留基线评审流程，
  须用户确认）。
- 若选项甲获确认，D4 实施仍需满足 S7 全部条件后方可动工（broker 组件、SYS_CHANGE、
  M5 覆盖）；若选项乙获确认，PERF_PLAN 变更记录 + 本 ADR D3 更新即闭环，无新组件。

## 6. 修订记录

### v1.1（2026-11-14）· D3 选项乙生效

- **用户确认**：2026-11-14 `/goal` 指令选择 **D3 选项乙**（性能阈值与产品目标
  对齐复评），并明确：不批准立即实施 D4 LocalService Broker、Global Section
  或共享内存 Ring；本次授权范围 = 评审文档修改 + 测试编写 + 非特权性能验证 +
  验收后提交推送；**不授权 M1-T5 产品开发或系统状态变更**。选项甲未被选用，
  其记录保留于 §3 D3（若 M1-T5 消费侧实测否定 p99 判据，按 D3 预案回到选项甲）。
- **阈值修订预注册**：`docs/tasks/M1_T4_PERF_PLAN.md` v1.1 §4 先于任何复测
  提交——分级规格（G1 必需 = NV12 720p30 沿用原始 TH-08 阈值；扩展验证 =
  NV12 1080p30 / BGRA 720p30 / BGRA 1080p30 按 TH-08E）、NFR-03 150ms 产品
  预算分解（传输段 B = 37.5ms p95 = 产品预算 25%）、TH-13 长时稳定窗口、
  TH-14 六段计时勾稽、Release 复测协议与 §3.5R 判定规则。
- **保留历史事实**（指令 §1）：M1-T4=PASS、原始 `PIPE_CARRIER=NO_GO`、
  TH-08 C2/C3/C4 失败记录、原始 perf.json/manifest/SHA-256 全部不改；
  新阈值与新测试使用新 run-id。
- **边界维持**（指令 §5）：P1-2 保持 CLOSED；P1-1 保持 OPEN（跨账户/
  per-service SID 真机验证 → M1-T6）；P1-3 保持 OPEN 直至适用范围明确且
  通过对应测试；KI-G0-1/KI-G0-2 保持 OPEN；不安装服务/驱动、不提权、
  不修改系统 ACL/注册表/安全策略。
- **500MB/s 表述纪律**（指令 §3）：记录为当前实现路径观测结果，不得定义为
  Windows Named Pipe 物理极限（U1 调优空间未验证，保持）。

## 7. 复评判定（回填区——复测完成后填写）

> 依 PERF_PLAN v1.1 §3.5R 机械判定；本节回填不改动 §1~§6。
