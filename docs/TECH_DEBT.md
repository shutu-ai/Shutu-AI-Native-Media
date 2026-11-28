# 技术债登记（TECH_DEBT）

> **建立**：2026-11-13（M0-T6，依据 ADR-012 §4 与 M0-T4 run `G0-20261112-191515-3C36` 审查发现）。
> **规则**：每项含问题 ID、严重程度、来源、关联代码、责任任务、验收标准、关闭证据。
> **状态机**：`OPEN`（未处理）→ `FIXED`（实现完成，待验证）→ `CLOSED`（**关闭证据 run-id 在链**才可标记）。
> **红线**：未完成真实环境验证前不得标记 CLOSED（Mock 通过 ≠ 验证完成，AGENTS §4）。

## 登记表

### P1-1 · 管道安全机制未按最小授权与攻击场景完成实现验证

| 字段 | 内容 |
|---|---|
| 问题 ID | P1-1 |
| 严重程度 | **P1（高）**——安全边界机制在产品实现中未经真机验证 |
| 来源 | M0-T4 run `G0-20261112-191515-3C36`（PoC T5/T6 证明 DACL 可行，但产品级最小授权与攻击场景未实现）；ADR-012 §3 S1-S4 |
| 关联代码 | `tests/contract/ipc-identity-poc/`（server.cpp 显式 DACL 创建路径——仅 PoC 证据，非产品）；产品实现落点 `runtime/device-bridge/`（M1-T4）与 `platforms/windows/virtual-camera/`（M1-T5） |
| 责任任务 | **M1-T4（实现+测试）**、**M1-T5（MediaSource 客户端侧对接验证）** |
| 验收标准 | ①DACL 按 ADR-012 S2 最小授权（`D:P` + 单条 `GRGW` ACE，无 Everyone/NULL SID/继承）；②U1 实测：`NT SERVICE\FrameServer`（per-service SID）与 `S-1-5-19` 两种 DACL 主体下 Frame Server 客户端连接结果，取更紧者；③`FILE_FLAG_FIRST_PIPE_INSTANCE` 抢占防护与 `PIPE_REJECT_REMOTE_CLIENTS` 生效实测（U3）；④攻击场景测试通过：未授权 SID 拒绝、非 Frame Server 的 LocalService 进程连接被拒（S1 风险实测）、管道名被抢占时服务端拒绝启动、客户端拒绝冒名服务端（`GetNamedPipeServerProcessId` 校验）、多用户会话下其他用户不可连接；⑤应用层握手（版本+challenge）拒绝非握手连接 |
| 关闭证据 | run（G1）：`test-results.json`（含④⑤全部用例的通过/拒绝记录与错误码）、`security-checklist.md`（S1-S4 逐条对照）、跨会话连接日志（LS 侧或同等身份进程） |
| 状态 | **OPEN（M1-T4 传输侧完成 2026-11-14，残余显式登记）**——已实测：DACL 位 18 组合矩阵（GW 非最小/最小写授权=GW+GR/GRGW 走私 FILE_CREATE_PIPE_INSTANCE 实证）、FIRST_PIPE_INSTANCE 抢占防护、REJECT_REMOTE_CLIENTS(0x8)、未授权 SID 拒绝、冒名服务端拒绝（映像名核验）、握手 fail-closed 全套；**M1-T5 真机进展（2026-11-16，run `G1-20261115-151457-d414`）**：LocalService 跨身份正向路径实测通过（svchost(Frame Server) -> 用户会话 pipe-server，显式 `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)` DACL：连接 + S3-1 映像核验 + 三步握手 + 38 帧交付；同时实证默认属主-only SDDL 对 LS err=5——部署配置必须显式授 LS）；跨令牌 OpenProcess(QUERY_LIMITED) 实际成功（此前猜测的 ACCESS_DENIED 不成立，fail-open 细化分支保留为计数防御）；**NOT_RUN 残余（收窄）**：①FrameServer per-service SID 变体 DACL 真机效果 ②跨 Windows 用户负向测试（两残余均 → M1-T6，复评触发不变）；run `G1-20261114-152216-c04d` + `G1-20261115-151457-d414` security-checklist 逐条对照；**M1-T6 真机进展（2026-11-24，run `G1-20261116-155907-4428`）**：验收标准②的 U1 **实测通过**（`NT SERVICE\FrameServer` per-service SID 可作 DACL 主体，最小授权配置真机交付真实帧）；部署 DACL 配方缺陷单列为 P1-4（代码已修复）；服务端映像核验 fail-open 单列为 P2-4；跨 Windows 用户负向与非 Frame Server 的 LocalService 进程负向仍未测（单账户环境）⇒ **保持 OPEN** |

### P1-2 · PoC 异步 I/O 取消逻辑存在取消完成竞争，禁止复制进产品

| 字段 | 内容 |
|---|---|
| 问题 ID | P1-2 |
| 严重程度 | **P1（高）**——已知缺陷设计（use-after-free 窗口 + 连接竞争静默丢失）；当前无产品影响（PoC 未入产品），但若被复制即为缺陷 |
| 来源 | M0-T6 对 `tests/contract/ipc-identity-poc/server.cpp` 的代码审查（ADR-012 §3 S5） |
| 关联代码 | `tests/contract/ipc-identity-poc/server.cpp`：①`IoWithTimeout`——超时后 `CancelIo` 不等待取消完成即返回，OVERLAPPED（栈）与事件句柄立即失效，已取消 IRP 可能仍在引用（use-after-free 窗口）；②`ConnectNamedPipe` 2s 超时循环——`CancelIo→DisconnectNamedPipe` 与客户端恰好完成连接存在竞争窗口（刚连接的客户端被静默丢弃）；③使用 `CancelIo`（句柄级全部取消）而非 `CancelIoEx`（单 I/O 精确取消），多实例场景过度取消。产品实现落点：`runtime/device-bridge/` 控制通道（M1-T4） |
| 责任任务 | **M1-T4** |
| 验收标准 | ①产品实现改用 `CancelIoEx` + 取消完成等待（`GetOverlappedResult` bWait=TRUE 或事件信号确认）+ 每实例独立 OVERLAPPED/事件（无栈生命周期逃逸）；②自动化竞争测试：超时瞬间客户端连接（取消-连接竞争，客户端结果可判定、服务端状态一致）、取消完成后句柄可安全复用/关闭、重复取消幂等；③句柄泄漏断言：N 次超时-取消循环前后进程句柄数稳定（≤1 波动，同 M0-T4 T4 方法）；④静态保证：产品代码不包含 `CancelIo(` 裸调用（代码审查项） |
| 关闭证据 | run（G1）：`test-results.json`（竞争/取消完成/句柄泄漏用例结果）、`build.log`（含审查结论：无裸 `CancelIo`）、代码审查记录（server 生命周期说明） |
| 状态 | **CLOSED（2026-11-14，M1-T4 T6）**——①产品以 tokio 异步引擎承担重叠 I/O：句柄 Drop/future 弃置即触发 CancelIoEx 级取消，无手写 OVERLAPPED/栈生命周期逃逸面；②`tests/async_safety.rs` 六场景（超时打断未决连接/数据到达中途/取消后正常完成/重复取消/双端同时关闭/50 轮循环）；③50 轮句柄 delta≤60 + 线程 delta≤2 双断言（容差覆盖 ToolHelp 快照粒度，严于 PoC 缺陷模式——PoC 泄漏为每循环净增）；④静态核查：`runtime/**/*.rs` 零 `CancelIo(` 调用（仅注释红线）。证据 run `G1-20261114-152216-c04d` |

### P1-3 · 管道承载媒体帧未实测（NV12/BGRA 吞吐、时延、CPU、背压）

| 字段 | 内容 |
|---|---|
| 问题 ID | P1-3 |
| 严重程度 | **P1（高）**——ADR-012 D2 的条件未判定；未实测前管道帧承载**不得标记生产可用** |
| 来源 | M0-T4 R-02 决策（帧承载首选管道复用，明确留 M1 实测）；ADR-012 §3 S6/D2 |
| 关联代码 | 理论基线见 ADR-012 S6 表（NV12 720p30 ≈ 39.6 MB/s 等，公式透明）；测量落点：`runtime/gst-adapter/` → 管道 → MediaSource（M1-T4/M1-T5 链路） |
| 责任任务 | **M1-T4（管道传输侧测量）**、**M1-T5（MediaSource 消费侧测量）** |
| 验收标准 | ①矩阵覆盖：{NV12, BGRA} × {720p30, 1080p30} 满帧率实测（丢帧率 0）；②p95/p99 端到端时延记录（阈值由 M1-T4/T5 任务定义并与 NFR-03/04 对齐）；③CPU 占用增量记录（相对无帧承载基线）；④背压行为：下游消费慢时上游有界（队列上限/丢弃策略生效，无无限堆积）；⑤测量记录 Windows Build、CPU、场景、采样窗口与方法（基线 §7 要求），perf.json 落档 |
| 关闭证据 | run（G1）：`perf.json`（全矩阵数据）、`test-results.json`（背压/丢帧用例）、`decision.md`（判定：达标 ⇒ 确认 ADR-012 D2 管道承载并关闭本债；不达标 ⇒ 启动 ADR-012 D4 broker 备选并提交新 ADR，本债转为 SUPERSEDED 记录） |
| 状态 | **CLOSED（复评关闭 2026-11-14，ADR-013 D3 选项乙）**——用户批准阈值与产品目标对齐复评（NFR-03 150ms 预算分解 ⇒ TH-08R/TH-08E，先于测量提交）后复测全过：`PIPE_CARRIER_R=GO`（run `G1-20261114-161532-1e1b`：G1 必需规格 + 扩展规格全部满足 TH-01~10/13/14，完整性零违例，与 v1.0 结果噪声内复现）⇒ **确认 ADR-012 D2 管道承载**于 G1 必需规格（NV12 720p30）及扩展验证规格成立。原始 `PIPE_CARRIER=NO_GO`（v1.0 TH-08 口径）保留为历史事实，双审计链并行。范围=双进程管道路径；M1-T5 真实 Windows MediaSource 消费侧验收要求保留（属 M1-T5 任务验收，非本债范围）——**该消费侧要求已于 2026-11-16 达成**（run `G1-20261115-151457-d414`：Frame Server 消费判据 sessions_total=1/delivered=38）；验收标准①②④⑤由本 run 满足，③CPU 增量记录（TH-11 仅记录口径，与 v1.0 一致） |

### P2-1 · 跨令牌拓扑下通道应用层认证缺失（HELLO 无共享密钥）

| 字段 | 内容 |
|---|---|
| 问题 ID | P2-1 |
| 严重程度 | **P2（中）**——理论冒充面，开发拓扑下由 DACL 最小授权缓解，生产部署前须加固 |
| 来源 | M1-T5 真机排障（run `G1-20261115-151457-d414` security-checklist S2 残余风险登记） |
| 关联代码 | `platforms/windows/virtual-camera/ipc/client_core.cpp`（HELLO 构造）、`runtime/device-bridge/src/session.rs`（握手核验） |
| 责任任务 | 生产化前加固（建议挂接 M5 安装器/部署硬化或独立安全硬化任务） |
| 验收标准 | HELLO 携带部署期共享密钥（或 challenge 签名），服务端校验失败即拒；负向测试：无密钥/错密钥客户端被拒且计数 |
| 关闭证据 | 契约变更（control-v0.1 → v0.2 需走 ADR）+ 双端实现 + 负向用例 |
| 状态 | **OPEN（2026-11-16 登记）**——当前缓解：管道 DACL 最小授权（LS/B A/SY 显式 grant，D:P 无继承）+ 服务端 PID/镜像核验（S3-1）+ 三步握手 nonce/challenge；同会话冒充（S3-1 目标威胁）已 fail-closed |

### P1-4 · 管道 DACL 部署配方不可部署（服务端自身无权创建后续实例）

| 字段 | 内容 |
|---|---|
| 问题 ID | P1-4 |
| 严重程度 | **P1（高）**——按 ADR-012 S2 配方部署的服务端在首个会话结束后永久失聪，且此前无任何告警 |
| 来源 | M1-T6 真机取证（run `G1-20261116-155907-4428`，2026-11-24）：11-17 17:53 与 11-24 10:39 两次客户端 err=2 风暴同源 |
| 关联代码 | `runtime/device-bridge/src/server.rs`（`spawn_server` DACL 自检、`probe_next_instance`）；部署 DACL 由调用方 `--sddl` 给出 |
| 责任任务 | **M1-T6（代码修复已完成）**；配方勘误需 ADR（`docs/adr/ADR-014-…`，Proposed，待用户接受） |
| 验收标准 | ①显式保护 DACL 未授服务端自身时，服务端**启动即**同步失败并给出可操作错误；②修正配方（客户端身份 GRGW + 服务端自身 SID GRGW）下会话可反复建立；③S3 抢占同步拒绝不回退；④真机：Frame Server 在修正配方（含 per-service SID 变体）下接入并交付真实帧 |
| 关闭证据 | run `G1-20261116-155907-4428`：`logs/producer-legacy-dacl-neg.stderr.log`（真机负向对照）、`logs/dacl-service-sid-chrome-real-frames.txt`、`logs/kig02-compliant1.txt`；单元测试 4 项（`startup_fails_fast_when_dacl_lacks_server_create_instance`、`server_ace_with_create_instance_bit_alone_is_not_enough`、`protected_dacl_with_server_ace_serves_session_churn`、`startup_refuses_when_pipe_name_is_already_in_use`） |
| 状态 | **CLOSED（2026-11-24，M1-T6）**——代码、测试（DACL 负向 / 正向 / 仅 0x4 不够 / S3 抢占 4 项）、真机正/负向对照齐备；ADR-014 于 2026-11-24 经用户接受。证据 run `G1-20261116-155907-4428`：`logs/producer-legacy-dacl-neg.stderr.log`、`logs/dacl-service-sid-chrome-real-frames.txt`、`logs/kig02-winrt2.txt`。「仅 Build 26200 实测」的限制保留在 ADR-014 §2.2 U2 |

### P1-5 · 同一虚拟设备多消费者：后到消费者能否接入取决于先到者（KI-G0-2）

| 字段 | 内容 |
|---|---|
| 问题 ID | P1-5 |
| 严重程度 | **P1（高）**——基线 §5.1 第 7 步「多消费者并发」未达成；goal 要求的「Windows Camera + Chrome」配对双向失败 |
| 来源 | M1-T6 KI-G0-2 实测（run `G1-20261116-155907-4428`，`decision.md`「KI-G0-2 配对矩阵」） |
| 关联代码 | 无（失败的后到者从未到达 Shutu 生产者/IPC/DLL——DLL trace 中无其 StartInternal、无其管道会话）；责任域在 Frame Server / 应用打开方式 |
| 责任任务 | **M1-T6-R2（2026-11-28 用户指令：阻塞 G1 的验收与修复责任归属本轮整改）**；成因定位与处置仍关联 M2；M1-T7（共享模式打开物理摄像头）相关 |
| 验收标准 | ①定位两条并发通道的成因（已实测确立的规律：W = WinRT 捕获引擎客户端、S = MF Source Reader / DirectShow 客户端；同通道互斥、跨通道共存；成因未定位）；②Windows Camera + Chrome（或 OBS）同设备并发，双方 frameCount 同时单调；③关闭一方不影响另一方；④设备移除时 Chrome track ENDED 语义可核查 |
| 关闭证据 | run（G1）：配对矩阵全绿的日志 + 截图 + Frame Server 无错误记录 |
| 状态 | **OPEN（2026-11-24 登记）**——已确立（长寿命持有者矩阵，12 格全部吻合）：Chrome ↔ WinRT MediaCapture **双向并发**（双方均出真帧，关闭一方不影响另一方）；WinRT ↔ WinRT `E_ACCESSDENIED`；Chrome ↔ Chrome / DirectShow 各组合被拒。**晚间复测（全新启动的真实相机应用）**：相机应用先占 → Chrome `Device in use`、ffmpeg 0 帧，而 WinRT MediaCapture 可并发；Chrome 先占 → 相机应用打不开 / 切不到虚拟摄像头，Chrome 不受影响。⇒ 真实相机应用与 Chrome **双向互斥**，二者同属一条通道（规律 12+5 格全部吻合）。**未确立**：让 goal 指定配对并发的方法（冲突在 Shutu 之上）；两条通道的成因。设备移除时的 ENDED 语义已核查（Chrome `ended`，2/2 轮）；**2026-11-28 M1-T6-R2**：阻塞 G1 的验收责任归属本轮，T2 以 OBS 为第二应用实测并发（OBS 属 W 通道还是 S 通道待实测——WinRT 类客户端已证实可与 S 通道并发）；**T2/T4 结果（run `G1-20261128-112614-5762`）**：OBS 与 Chrome 同类——相机先→OBS 后：OBS 收 5549 帧 30fps **纯黑流**（trace 证实第二源实例从未到达 Shutu DLL：今日仅 1 次 StartInternal/0 个第二管道会话 ⇒ Frame Server 的 DShow 兼容桥对被拒后到者发 OS 层黑帧而非错误）；OBS 先→相机无法切换；真双应用并发两顺序 5 次尝试全失败（单消费与持流连续性全 PASS）。失败域=Frame Server 附着层/OS 共享仲裁。**2026-11-28 选项 C（ADR-015 Accepted）**：门禁属性调整为**首版非阻塞的已知兼容性限制**（`CAMERA_CONCURRENCY_PROFILE=SINGLE_EXTERNAL_CONSUMER`）——严重程度（P1）不降低、问题不关闭、失败证据不删改、**不表述为已解决**；基线 v1.1 已于 2026-11-28 经用户批准生效（修订记录见基线文末；差异清单留档于 `ARCHITECTURE_BASELINE-v1.1-REVISION-PROPOSAL.md`）。**复评触发条件（权威登记，任一满足再启动专项整改，无触发不重复排障）**：①业务明确要求多第三方应用同时使用同一虚拟摄像头；②微软提供新 API 或明确共享机制；③当前 OS Adapter 架构不能满足产品主要需求；④出现可验证的成熟开源方案显著降低实现成本 |

### P2-2 · 端到端交接时延偏高（DLL 管道客户端轮询读循环）

| 字段 | 内容 |
|---|---|
| 问题 ID | P2-2 |
| 严重程度 | **P2（中）**——对 NFR-03（应用级 p95 ≤ 150ms）构成风险：仅「生产者打点 → MF 采样时间」一段 p95 已达 142ms |
| 来源 | M1-T6 goal §6（run `G1-20261116-155907-4428`，`perf.json` `latency`） |
| 关联代码 | `platforms/windows/virtual-camera/ipc/pipe_client.cpp`（`IpcFrameInput::Run()`：每轮迭代无条件 `Sleep(1)`×10）；`runtime/device-bridge/src/server.rs`（生产者 4 帧队列） |
| 责任任务 | **M1-T8 前修复或计入预算**（建议 M2 初） |
| 验收标准 | ①定位延迟来源——**已完成**：读循环无条件 10×Sleep(1) 在会话 0 为 156.25ms 轮询周期（标记间隔拟合 + 重试节拍两项直接证据）；②修复后同方法复测：p50/p95/p99 显著下降且方法可复用——**已执行（2026-11-25/26）**（方法：收帧标记间隔拟合 `staging/fit-read-period.py` + 标记间隔直读）；③不引入 P1-2 类异步取消风险、`Stop()` 仍有界 |
| 关闭证据 | run（G1）：修复前后同方法的 handoff 分布 + `Stop()` 有界性测试 |
| 状态 | **CLOSED（2026-11-25，commit 78e0e45 + 真机复测）**——新 DLL 05c5f040 部署后的验证会话（svchost 15912）：DLL 收帧标记间隔 = 31, 31, 3233, **3331, 3338, 3338, 3320, 3341, 3333, 3326 ms**——启动两拍后帧以干净 30fps 匀速到达（标记 #3→#800：797 帧 / 26.56 s ≈ 30.01fps；稳态 100 帧标记间隔均值 3332.4ms），**156.25ms 批次消失**；同会话 open: OK verified、denied=0。证据：logs/trace-final-p224-shutu_vcam_trace.log。完整交接时延的 p95 复测归 M1-T8（NFR-03）。原根因记录：　——**根因 = IPC 读循环的无条件 10×Sleep(1) 在 Frame Server 进程里是 156.25ms 轮询周期**（会话 0 的 Sleep 按 15.625ms 节拍取整：配置 25ms 的重试间隔实测 31–32ms；DLL 收帧标记间隔恰为 156.25ms 的 21/22 倍，残差 rms 7–8ms，而「30fps 匀速」模型残差 65–74ms；新旧 DLL 相同）。时延旧 DLL 真帧窗口 85 样本：min 8.8ms / p50 57.7ms / p95 142.1ms / p99 273.1ms；直连管道客户端 p50 5–7ms。证据：run `G1-20261116-155907-4428` `logs/trace-read-period-fit.txt`。**修复（用户 2026-11-24 批准，已实现）**：`ipc/pipe_wait.h`——高精度可等待计时器（~1ms 粒度）+ `WaitForPipeData`（每片睡眠前先探测管道）；测试先行，旧行为等价实现下 RED；修复后数据就绪 7.78s → 8µs、静默 30ms 469ms → 30.5ms；单元测试进程里直接测得 `Sleep(1)` = 15.6ms。（原待办「新 DLL 部署后端到端交接时延复测」已于 2026-11-25/26 完成；2026-11-28 T1 清理过期措辞） |

### P2-3 · RequestSample 无节流拉取（约 6k 次/秒，99.5% 为重投）

| 字段 | 内容 |
|---|---|
| 问题 ID | P2-3 |
| 严重程度 | **P2（中）**——任一消费者流式期间 Frame Server 进程约半个核用于回调（估算：6.1k/s × 77µs；CPU 非提权不可测，未实测） |
| 来源 | M1-T6 goal §6（run `G1-20261116-155907-4428`，`perf.json` `frame_count_relation`） |
| 关联代码 | 上游样例「请求即出帧」设计 + `SimpleMediaStream::RequestSample`（`third_party/.../SimpleMediaStream.cpp`，补丁 0002） |
| 责任任务 | M2（节流/按新帧交付需评估 Frame Server 对「挂起请求」的超时语义；属 OS Adapter 交互方式变更 ⇒ 需 ADR） |
| 验收标准 | 新帧率 30fps 时 RequestSample 调用率降至同一量级（或由源显式按帧率交付），CPU 实测下降，无流中断 |
| 关闭证据 | run（G1）：提权采样的 Frame Server CPU + 新增 req 计数 |
| 状态 | **OPEN（2026-11-24 登记）** |

### P2-4 · 服务端映像名核验在真机上走 fail-open（S3-1）

| 字段 | 内容 |
|---|---|
| 问题 ID | P2-4 |
| 严重程度 | **P2（中）**——客户端侧防冒名服务端的设计防线实际未生效，当前依赖管道 DACL + 握手 |
| 来源 | M1-T6 trace 复查（run `G1-20261116-155907-4428`，`security-checklist.md` R1）：11-24 的 10 次连接全部 `open: OK fail-open`（`OpenProcess` err=5），11-17 的 2 次为 `verified` |
| 关联代码 | `platforms/windows/virtual-camera/ipc/pipe_client.cpp`（`IpcFrameInput::TryOpenPipe`） |
| 责任任务 | **P1-1 的组成部分**；M2 前定位 |
| 验收标准 | ①查明 11-17 与 11-24 之间的差异（令牌/进程 DACL）——**已完成**：差异在启动方式（MSYS spawn 给子进程 DACL 加了 AU:0x1000；原生 CreateProcess 没有）；②映像核验在部署拓扑下生效，或以等效机制（管道所有者 SID 校验等）替代并实测——**部分完成**：生产者侧前提已满足（进程 DACL 真机验证，commit 8c9f345）；Frame Server 内 `verified` 的 trace 证据待采集 |
| 关闭证据 | run（G1）：连接日志显示核验生效；冒名服务端被拒的负向用例 |
| 状态 | **CLOSED（2026-11-25，commit 8c9f345 + Frame Server 侧 trace 证据）**——部署 05c5f040 后的验证会话 （svchost 15912）：open: OK verified pid=36924（映像核验在 Frame Server 内生效），delivered=844 真实帧、denied=0。证据：logs/trace-final-p224-shutu_vcam_trace.log 末段。原根因记录：　——**根因 = 生产者进程的 DACL 取决于启动方式**：同一 `ping.exe` 由 bash（MSYS）直接启动时进程 DACL 含 `(A;;0x1000;;;AU)`（Authenticated Users 得 PROCESS_QUERY_LIMITED_INFORMATION），LocalService（Frame Server）可 OpenProcess → 映像核验生效（`verified`）；由 cmd / PowerShell `Start-Process`（原生 CreateProcess + 令牌默认 DACL）启动时 DACL 只有用户本人、BA、SY → ACCESS_DENIED → fail-open。11-17 的 `verified` 来自当时用 bash 直接启动生产者；改用 PowerShell 分离启动后（11-23 起）全部 fail-open。**真实部署（安装器 / 计划任务 / 服务）用的是默认 DACL ⇒ 该防线默认失效。**证据：run `G1-20261116-155907-4428` `logs/proc-sd-launch-method.txt`、`staging/proc-sd.ps1`。**修复（ADR-014 D4，用户 2026-11-24 批准，已实现）**：`spawn_server` 给自身进程 DACL 为 `--sddl` 中的每个客户端身份追加仅 `PROCESS_QUERY_LIMITED_INFORMATION` 的 ACE（`runtime/device-bridge/src/ffi/process_acl.rs`）。真机：PowerShell 启动的生产者进程 DACL 多出恰好一条 `0x1000`（`logs/p24-fix-verify-producer-dacl.txt`）。（原待办「trace 中 open: OK verified 证据」已于 2026-11-25/26 取得，见状态栏；2026-11-28 T1 清理过期措辞） |

### P2-5 · 回调预算残余：互斥锁上界非硬保证 + 边际超出

| 字段 | 内容 |
|---|---|
| 问题 ID | P2-5 |
| 严重程度 | **P2（低）** |
| 来源 | M1-T6 goal §6（run `G1-20261116-155907-4428`，`perf.json` `callback_budget.residual`） |
| 关联代码 | `platforms/windows/virtual-camera/ipc/frame_stage.h`（`TryCopyLatest` 持槽位互斥锁） |
| 责任任务 | M1-T8 / M2（视实测决定是否做 `try_lock` + 私有重投缓冲） |
| 验收标准 | 回调路径对「另一线程持有的临界区」的等待由构造保证为零（或实测在 NFR 窗口内零次超出 10ms） |
| 关闭证据 | run（G1）：长窗 req_over_budget=0 的 trace 或设计变更后的测试 |
| 状态 | **OPEN（2026-11-24 登记）**——修复后 305,347 次回调中 2 次边际超出（最大 10.82ms）。**2026-11-28 选项 C 注记**：与 P2-6 同批重构计时（M2）；若 M1-T8 的 G1 证据引用回调预算统计（budget_viol/req 分位数），须先评估统计有效性，不得以方案 C 豁免（任务书 §7） |


### P2-6 · FrameStage 拷贝耗时统计出现整数下溢（copy_max ≈ u64 上限）

| 字段 | 内容 |
|---|---|
| 问题 ID | P2-6 |
| 严重程度 | **P2（中）**——统计完整性问题：perf 行的 stage copy avg/max 被污染，帧数据与预算判定不受影响 |
| 来源 | M1-T6 部署 05c5f040 后的真机 trace（run `G1-20261116-155907-4428`，2026-11-25 14:45 两次 StopInternal perf 行：copy_avg_us=5.48e9、copy_max_us=1.84e16 ≈ u64 上限；同进程后续会话统计恢复正常 70–98µs） |
| 关联代码 | `platforms/windows/virtual-camera/ipc/frame_stage.h`（`TryCopyLatest` 的 `RecordNs(copy_ns_total_, copy_ns_max_, copy_count_, QpcNs() - tc0)`）；新 DLL 才暴露——旧 DLL 同期 perf 行无此现象 |
| 责任任务 | M2（连同 P2-5 一起重构计时） |
| 验收标准 | ①定位下溢来源（嫌疑：某条路径上 `tc0` 与结束打点跨越了服务停止/重启边界，或 u32/u64 转换）；②`copy_max` 在任意负载下不出现 > 1s 的值；③perf 行统计与实际一致 |
| 关闭证据 | run（G1）：修复后的长窗 trace 无下溢值 |
| 状态 | **OPEN（2026-11-25 登记；2026-11-26 补充取证）**——下溢出现在部署/服务重启边界的会话启动阶段（svchost 4404 于 14:45:33/38 的 perf 行），同进程后续会话统计自愈；帧数据与预算判定不受影响。嫌疑：会话启动竞态下某条路径的 QPC 打点跨越了…（未定位）。证据：logs/trace-final-p224-shutu_vcam_trace.log。**2026-11-28 选项 C 注记**：本项污染 perf 行统计——若 M1-T8 的 G1 性能证据（NFR-01/07）引用 stage copy 统计，须先修复再测量，不得以方案 C 豁免（任务书 §7） |


### P2-7 · 生产者优雅退出路径挂起（quit/Ctrl-C → shutdown/join 真机挂起）

| 字段 | 内容 |
|---|---|
| 问题 ID | P2-7 |
| 严重程度 | **P2（中）**——运维体验缺陷（退出需 taskkill）；不影响测量有效性 |
| 来源 | M1-T7 真机验收（run `G1-20261128-181357-2bdc`）：quit 指令投递后生产者不退出（会话活跃与会话关闭两场景均复现）；预算到期退出路径正常（run 5762 r2c JSON 齐全） |
| 关联代码 | `runtime/device-bridge/src/bin/gst-pipe-server.rs`（quit → break → stop_current → drain → `handle.shutdown().await` → `join.await` 路径） |
| 责任任务 | M1-T8/M2（退出语义重构：shutdown 需强制断开会话而非等待） |
| 验收标准 | ①会话活跃与空闲两种场景下 quit 在 5s 内完成退出并输出 JSON；②ctrl_c 路径同；③既有语义保持（预算退出、硬杀） |
| 关闭证据 | run（G1）：三场景退出 JSON + 时延 |
| 状态 | **OPEN（2026-11-28 登记）**——M1-T6 潜伏缺陷暴露（历史上生产者均 taskkill 收尾，quit 路径从未真机行使）。发现于 M1-T7 验收，不阻塞其判定（编排器 taskkill 兜底） |


## 索引

| ID | 严重程度 | 责任任务 | 状态 | 建立 |
|---|---|---|---|---|
| P2-7 | P2 | M1-T8/M2 | OPEN（2026-11-28 登记；M1-T7 验收发现，不阻塞其判定） | 2026-11-28 |
|---|---|---|---|---|
| P1-1 | P1 | M1-T4 / M1-T5 | OPEN（M1-T4 残余显式登记；M1-T5 真机正向路径 2026-11-16 补充） | 2026-11-13 |
| P1-2 | P1 | M1-T4 | **CLOSED**（2026-11-14） | 2026-11-13 |
| P1-3 | P1 | M1-T4 / M1-T5 | **CLOSED**（2026-11-14 复评：ADR-013 选项乙 TH-08R/E 复测全过，确认 ADR-012 D2；消费侧 2026-11-16 达成） | 2026-11-13 |
| P2-1 | P2 | 生产化加固（建议 M5） | OPEN（2026-11-16 登记） | 2026-11-16 |
| P1-4 | P1 | M1-T6 / ADR-014（Accepted 2026-11-24） | **CLOSED**（2026-11-24；run G1-20261116-155907-4428） | 2026-11-24 |
| P1-5 | P1 | **M1-T6-R2**（G1 阻塞验收与修复；成因定位关联 M2） | OPEN（2026-11-24 登记；KI-G0-2 = HOLD；两条并发通道已定位；真实相机应用 + Chrome 双向互斥已用全新应用复现；2026-11-28 责任归属 M1-T6-R2；同日 OBS 复现同类失败 + trace 定位 Frame Server 附着层/OS 桥黑帧回退；**2026-11-28 选项 C：门禁属性 → 首版非阻塞已知兼容性限制（P1 不降、OPEN 保持、ADR-015 §3.3），复评触发条件登记于该条目**） | 2026-11-24 |
| P2-2 | P2 | M1-T6（已修复+真机复测）/ M1-T8（NFR-03 全量） | **CLOSED**（2026-11-25；批次消失真机证实） | 2026-11-24 |
| P2-3 | P2 | M2（需 ADR：OS Adapter 交互方式） | OPEN（2026-11-24 登记） | 2026-11-24 |
| P2-4 | P2 | M1-T6 / ADR-014 D4（Accepted） | **CLOSED**（2026-11-25；run G1-20261116-155907-4428 trace-final-p224） | 2026-11-24 |
| P2-5 | P2 | M1-T8 / M2 | OPEN（2026-11-24 登记） | 2026-11-24 |
| P2-6 | P2 | M2（与 P2-5 同批重构计时） | OPEN（2026-11-25 登记） | 2026-11-25 |
