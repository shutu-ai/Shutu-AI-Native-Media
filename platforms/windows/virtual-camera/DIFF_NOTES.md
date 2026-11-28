# DIFF_NOTES.md — 上游 Windows-Camera Sample 修改清单（M1-T5 + M1-T6）

> vendored 基线：`third_party/Windows-Camera` @ commit
> `626f8b19c5f367602f2e89c6b314573d3776c9df`（2026-09-21，MIT）。
> 该目录在主仓库 gitignore（独立 .git 可本地 diff）；本文件是上游差异的
> **权威语义清单**（AGENTS §4：Track A/上游差异逐条记录）。
> 内容级变更量（`git diff --ignore-all-space`）：>3 文件 +190/-1（真机排障迭代后：时域锚定修复 + 诊断 trace + D1 样本数；语义以本清单为准，2026-11-16 更新）。
> 原始 diff 含少量块级空白/缩进归一（补丁应用所致），语义变更以本清单为准。
>
> **M1-T6 追加（2026-11-17，run G1-20261116-155907-4428）**：版本化补丁改为两条按序应用
> （`0001-m1t5` + `0002-m1t6-720p-perf-trace`，190 行）；预期哈希表升级为 M1-T6 最终态；
> apply 脚本幂等判定改为**内容优先**（vendored 克隆可合法停在本地 patch-state 分支）。
> M1-T6 差异见 §7。

## 1. SimpleMediaStream.h（+12 语义行）

| # | 变更 | 内容 | 理由 |
|---|------|------|------|
| H1 | 新增 include | `#include "pipe_client.h"`（Shutu IPC 读端） | 接入 IPC 帧源 |
| H2 | 新增 6 成员 | `m_spIpcInput`（IpcFrameInput 唯一指针）、`m_ipcPipeName[128]`（ClientConfig 稳定存储）、`m_ipcServerImage[64]`（默认 pipe-server.exe）、`m_ipcWantFormat/m_ipcWidth/m_ipcHeight`（媒体类型快照）、`m_ipcBudgetBlockedUntil`（断路器冷却）、`m_ipcBudgetMs=10`（硬预算，文档化） | 任务字段 5：预算 ≤10ms；字段 3：占位帧降级 |

## 2. SimpleMediaStream.cpp（+139/-1 语义行，7 处）

| # | 位置 | 变更 | 语义 |
|---|------|------|------|
| C1 | include 区 | `#include "client_core.h"` | kPixelFormat* 常量 |
| C2 | StartInternal | 媒体类型快照：width/height/subType→`m_ipcWantFormat`（NV12→1、RGB32→2，其余 0=不启用 IPC）；首次启用时环境变量解析（`SHUTU_VCAM_PIPE`→NormalizePipeName，默认 `shutu-vcam-frame-v1`；`SHUTU_VCAM_SERVER_IMAGE` 默认 `pipe-server.exe`）→DefaultConfig→`IpcFrameInput::Start()` | 生产环境 Frame Server 不见用户 env，默认名兜底；svchost 场景部署项见 M1-T6 |
| C3 | StopInternal | `m_spIpcInput->Stop()`（停线程 JOIN，≤15s 有界） | 生命周期对齐 |
| C4 | Shutdown | `m_spIpcInput.reset()` | 释放 |
| C5 | RequestSample | **核心**：RUNNING+预算闸开启时 `TryCopyLatest`（QPC t0/t1 计时）；Ok→`ipcCopied`，帧间隔 >10ms→`CountBudgetViolation`+1s 冷却+DEBUG_MSG；`!isNew`→`CountRedelivery`；Empty/FormatMismatch/SizeMismatch/断路器闭合→`CountPlaceholder` 并回落上游 CreateFrame 测试卡路径 | 最新帧胜出；超预算不阻塞回调走占位；M1-T5 无色彩/尺寸转换（失配=占位+计数，完整协商属 M1-T6） |
| C6 | RequestSample 尾部 | **唯一内容级删除行**：`RETURN_IF_FAILED(sample->SetSampleDuration(333333));` → 条件化：IPC 帧用 envelope duration_ns/100（回落 333333）；`SetSampleTime` 保持上游 MFGetSystemTime()；IPC 帧附 `SetUINT64(MFSampleExtension_DeviceTimestamp, pts_ns/100)` | PTS 传递（任务字段 4）；上游默认时长保留为回落值 |
| C7 | （注释） | 各插入点 `// Shutu M1-T5:` 标记 | 可回溯性 |
| C8 | StartInternal/StopInternal/RequestSample | 诊断 trace 调用（shutu_trace.h，真机排障新增）：门决策快照、Start() 结果、交付帧采样（seq%100）、占位帧采样（静态计数%200）、Stop 统计摘要 | 真机排障决定性工具（trace-salvage-pre.txt 定位时域缺陷）；仅状态迁移/采样点写入，不在逐帧热路径 |

## 2b. MediaSourceUT_Common.cpp（+3 语义行，1 处）

| # | 变更 | 内容 | 理由 |
|---|------|------|------|
| D1 | 流测试循环 | `LOG_COMMENT(L"Read 300 samples ...")` 且循环上限 30 → 300 | 30 样本窗 ~0.2s（激活/EVR 开销为主），不足以覆盖 IPC 客户端 connect+握手+首帧排水（~0.3s）；300 样本给 ~2.2s 流窗。校验逻辑不变。真机 3 轮 299/300 valid 实证 |

## 2c. 新增文件（platforms/windows/virtual-camera/ipc/，非上游）

`shutu_trace.h`：诊断跟踪器（双路径 fopen：LocalService Temp + ProgramData\Shutu 回退 + OutputDebugStringA；仅状态迁移/采样点写入；打开失败静默禁用——诊断永不破坏客户端）。M1-T6 perf 构建前评估 env 开关条件化（decision.md key_decision 12）。

## 3. VirtualCameraMediaSource.vcxproj（+24 语义行，3 组）

| # | 变更 | 内容 |
|---|------|------|
| P1 | 4× ClCompile | `..\..\..\..\..\platforms\windows\virtual-camera\ipc\{envelope_codec,control_codec,client_core,pipe_client}.cpp`，各 `<PrecompiledHeader>NotUsing</PrecompiledHeader>`（上游用 pch.h，Shutu TU 不用 PCH） |
| P2 | 4× ClInclude | shutu_ipc.h / client_core.h / frame_stage.h / pipe_client.h |
| P3 | 1× ItemDefinitionGroup（无条件，targets import 前） | AdditionalIncludeDirectories += ipc 目录（四配置共用；不改上游既有编译开关） |

## 4. 明确不做（与上游保持一致）

- （M1-T6 已扩展，见 §7-1）媒体类型协商：M1-T5 保留上游 640×480@30；M1-T6 以 §7-1 的受控清单替换。
- 不改 COM 注册/激活 dllmain/AugmentedMediaSource* /HWMediaSource*。
- 不引入新第三方依赖进 Sample（ipc/ 目录仅 Win32 + C++17 STL）。
- 不动 `--sddl`/DACL 相关（客户端零 ACL 变更；服务端授权属部署项）。

## 7. M1-T6 追加差异（patch 0002-m1t6-720p-perf-trace，2026-11-17）

### 7-1. SimpleMediaStream.cpp/.h — 720p 真实协商 + 回调性能面（goal §2/§6）

| # | 位置 | 变更 | 语义 |
|---|------|------|------|
| T1 | Initialize | 媒体类型 2→4，统一 `makeVideoType(cols,rows,subtype)` 构建：**[0]=NV12 1280×720（栈默认择型）**、[1]=NV12 640×480、[2]=RGB32 640×480、[3]=NV12 640×360（格式切换场景），全部 30fps 渐进 | goal §2「720p 真实协商」；640×360 供 §7 格式切换实测；占位生成器几何参数化无需改动（已核对 SimpleFrameGenerator 全文） |
| T2 | SimpleMediaStream.h | 新增 `m_perfReqNsTotal/m_perfReqNsMax/m_perfReqCount`（RequestSample 成功路径耗时累计；MF 回调线程写、m_Lock 保护） | goal §6「RequestSample duration」 |
| T3 | RequestSample | 入口 QPC 锚 + 尾部成功路径计时导出（全回调跨度：分配+Lock2D+拷贝+出队前全部） | goal §6 回调预算审计的数据源 |
| T4 | RequestSample | seq%300 采样 `audit:` trace：`sample_time_100ns`（MFGetSystemTime）vs `dev_ts_100ns`（生产者 PTS/100）vs `handoff_us` | goal §6「SetSampleTime vs FrameEnvelope PTS 时基审计」——两者同为 QPC 派生域，差值=生产者→相机栈交接时延 |
| T5 | StopInternal | `perf:` 汇总 trace（Stop 前、join 前读取）：req avg/max/n + 拷贝环 p50/p95/p99/max + stage wait/copy/pub avg/max + budget_viol/ph/redeliv | goal §6；trace 门控（§7-3）默认关闭，测量 run 显式开启 |

### 7-2. ipc/ 基建（主仓库文件，非上游 diff）

- `frame_stage.h`：新增 `StagePerf`（wait/copy/publish 各 total/max/count，全 atomic relaxed）+ `QpcNs()`；Publish/TryCopyLatest 计时插桩（wait 含所有返回路径，copy 仅 Ok）。回调预算审计「mutex wait + copy time」的直接数据源。
- `shutu_ipc.h`：新增 `PerfSnapshot` + `SortedNsPercentile`（近邻秩）/`MakePerfSnapshot`。
- `pipe_client.h/.cpp`：IpcFrameInput 新增 1024 槽拷贝环（仅 Ok 计入）→ `copy_perf()`；`stage_perf()` 透传。
- `shutu_trace.h`：**默认关闭**（goal §8）；开启 = `SHUTU_VCAM_TRACE=1` 或 `C:\ProgramData\Shutu\trace.enabled` 标记文件（svchost 不可见用户 env 的运维路径）；InitOnceExecuteOnce 进程级缓存（标记须在进程启动前放置）；`ProbeNow()` 无缓存探针供测试。
- `shutu-tests/test_perf.cpp`（新）：StagePerf 计数、1024 并发 stress（720p 发布×300 vs 消费者连拷——**实测回调侧最大等待 0.7–1.8ms ≪ 10ms 预算**）、分位数精确锚、trace 门控语义、IpcFrameInput 环空态。
- `shutu-integ/integ_main.cpp`：轮询环加 NV12 拷贝排水（`--copy-w/--copy-h`，默认 640×480）→ JSON 导出 copy p50/p95/p99/max + stage 拆分（通道级真管道数据）。

### 7-3. 诊断条件化语义（goal §8）

正常 run（无 env、无标记）零写入零调试输出——由 test_perf 的门控断言 + 真机 §8 场景验证。测量场景（§6 性能窗）须先放标记文件再启动 Frame Server/宿主，用后删除（§9 残留清单含此项）。

### 7-4. 2026-11-24 追加（patch 0002 重新生成；真机取证 run `G1-20261116-155907-4428`）

| # | 位置 | 变更 | 语义 |
|---|---|---|---|
| T6 | `ipc/frame_stage.h` | `TryCopyLatest` 新增末参 `now_ms`（GetTickCount64 域）+ `staleness_ms_`（默认 1000ms，测试缝 `set_staleness_ms`）：超龄帧返回 `Empty`；`now_ms==0` 保持遗留无界行为 | goal §5.2：生产者被杀后画面此前**冻结在最后一帧**，现 ~1s 后走占位路径；1s 宽限骑过切换期瞬断。陈旧判定先于几何比较 |
| T7 | `SimpleMediaStream.cpp/.h` | 新增 `PlaceholderCache m_placeholder`：`StartInternal` 渲染一次降级卡；`SetRGBMask` 改为类外定义并在其中重渲染；`RequestSample` 占位路径改为行 memcpy，失败路径先 `Unlock2D` 再返回；新增 `PreparePlaceholderLocked()` | goal §6：上游 `SimpleFrameGenerator` 每次 RequestSample 逐像素重渲染（720p 实测 15–33ms/帧，100% 超 10ms 预算且不在预算统计内）。修复后真机：占位回调均值 99µs、0 次超预算 |
| T8 | `ipc/placeholder_cache.h`（新） | `Prepare`（渲染器模板，成功才提交）/ `Matches` / `CopyTo`（NV12：Y 在 dest、UV 在 dest+pitch*h；BGRA 行拷贝） | 归属 Shutu 自有代码，不进入上游 diff |
| T9 | `ipc/callback_budget.h`（新） | `kCallbackBudgetMs` / `kNsPerMs` / `ExceedsCallbackBudget()`——预算换算的唯一定义 | 独立代码审查发现初版把 ms×10,000,000（阈值成了 100ms）；以单元测试固定 |
| T10 | `SimpleMediaStream.cpp` RequestSample | 计时锚前移到**取流锁之前**；新增 `m_perfReqOverBudget` / `m_perfReqFirstNs` / `m_perfLockWaitNsMax`；整回调跨度写入 `RecordReqNs` 环 | 预算覆盖**整个回调**（锁等待+分配+拷贝/占位+事件队列），不再只包 TryCopyLatest |
| T11 | `SimpleMediaStream.cpp` StopInternal | `perf:` 行新增 `req_first_us` / `req_over_budget` / `lock_wait_max_us` 与 `req p50/p95/p99`；`budget_viol` **改名** `copy_over_budget` | 字段名变更：T5 行的 `budget_viol` 自此不再存在 |
| T12 | `ipc/pipe_client.h/.cpp` | 性能环泛化为嵌套 `NsRing`（`copy_ring_` / `req_ring_`）；新增 `RecordReqNs` / `req_perf()`；向 `TryCopyLatest` 传 `NowMs()` | — |
| T13 | `ipc/shutu_trace.h` | trace 门由 `INIT_ONCE` 改为 interlocked 整数状态机（commit 3bc03f0，2026-11-23：Frame Server 0xC00000F1 四次崩溃的根因修复） | 诊断设施不得杀死媒体宿主 |
| T14 | `shutu-tests/test_perf.cpp` | 新增 `TestStageStaleness`（10）、`TestPlaceholderCache`（~125）、`TestReqPerfRing`（7）、`TestCallbackBudget`（13）；合计 445 检查 | `serve_720p_us` ≈ 27–43µs；持锁压力 `wait_max` 0.39–0.68ms |
| T15 | `ipc/pipe_wait.h`（新，2026-11-25） | `FineTimer`（高精度可等待计时器，~1ms 粒度，不改系统定时器精度）+ `WaitForPipeData`（数据到达 / 停止 / 超时任一先到） | P2-2：旧循环 `10×Sleep(1)` 在 Frame Server 进程里是 156.25ms 轮询周期（`Sleep(1)` = 15.625ms 节拍） |
| T16 | `ipc/pipe_client.cpp` | 服务循环用 `WaitForPipeData(pipe, &stop_flag_, 10ms)` 取代无条件睡眠 | 交接时延 p50 58ms / p95 142ms 的根因；单元测试 7.78s → 8µs |
| T17 | `runtime/device-bridge`（Rust 侧） | `spawn_server` 给自身进程 DACL 追加仅 `PROCESS_QUERY_LIMITED_INFORMATION` 的 ACE（ADR-014 D4） | 让本 DLL 的服务端映像核验（S3-1）在默认部署下可生效 |

**已知残余（见 `docs/TECH_DEBT.md`）**：P2-2 交接时延——已修复（T15/T16，commit 78e0e45）并完成真机复测（2026-11-25/26：30fps 匀速到达、156.25ms 批次消失，P2-2 CLOSED）；P2-3 RequestSample 无节流拉取（未修）；P2-5 回调预算残余（互斥锁上界非硬保证；305,347 次回调中 2 次边际超出，未修）。

## 5. 构建/复现

```powershell
# 全链（tests + integ + MediaSource DLL），SolutionDir 注入已固化：
pwsh -File platforms/windows/virtual-camera/build-shutu-ipc.ps1 -Configs Release
# 证据级全量重建：
pwsh -File platforms/windows/virtual-camera/build-shutu-ipc.ps1 -Configs Release -Rebuild
```

产物：`third_party/Windows-Camera/Samples/VirtualCamera/x64/Release/VirtualCameraMediaSource.dll`（含 Shutu IPC 读端）。

## 6. 与 Rust 参考实现的已记录偏离（client.rs 对照）

| 偏离 | Rust client.rs | M1-T5 C++ | 依据 |
|------|----------------|-----------|------|
| 生命周期 | 一次性 run()（SHUTDOWN/ERROR/读超时即退出） | 常驻：SHUTDOWN→Idle 停止（语义同 Rust）；其余断连→backoff 自动重连 | 任务字段 5「断连自动恢复」 |
| 时域锚定 | OnConnected 由调用方喂当前时刻 | Run() 在 OnConnected 前显式 `OnTick(NowMs())`（修复 stale now_=0 首连即超时；Rust 侧由调用结构天然保证） | 真机根因 #1（trace-salvage-pre.txt）；S1 reconnects 1→0 验证 |
| S3-1 细化 | 不适用（Rust 参考无此检查） | OpenProcess 跨令牌 ACCESS_DENIED 时 fail-open + identity_checks_denied 计数（同会话冒充路径保持 fail-closed）；真机证实 LocalService 跨令牌 OpenProcess 实际成功，分支未触发 | 奇异令牌拓扑防御；残余风险（HELLO 无共享密钥）登记 TECH_DEBT P2 |
| 复归阀门 | 无 | 连续 90 拒锚点检查→重锚定到来流，计数 anchor_resets | 运维未带 --generation 重启的自愈；带 generation 时原生语义不受影响（S2 实测 anchor_resets=0） |
| src 纯度 | Rust 侧 serde-free 手写解析 | C++ 侧同序手写解析（金样 43 向量同源验证） | M1-T3 契约规则 |
