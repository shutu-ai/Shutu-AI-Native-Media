# DIFF_NOTES.md — 上游 Windows-Camera Sample 修改清单（M1-T5）

> vendored 基线：`third_party/Windows-Camera` @ commit
> `626f8b19c5f367602f2e89c6b314573d3776c9df`（2026-09-21，MIT）。
> 该目录在主仓库 gitignore（独立 .git 可本地 diff）；本文件是上游差异的
> **权威语义清单**（AGENTS §4：Track A/上游差异逐条记录）。
> 内容级变更量（`git diff --ignore-all-space`）：>3 文件 +190/-1（真机排障迭代后：时域锚定修复 + 诊断 trace + D1 样本数；语义以本清单为准，2026-11-16 更新）。
> 原始 diff 含少量块级空白/缩进归一（补丁应用所致），语义变更以本清单为准。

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

- 不改 Sample 的媒体类型协商（640×480@30 NV12/RGB32 硬编码保留——M1-T6 协商范围）。
- 不改 COM 注册/激活 dllmain/AugmentedMediaSource* /HWMediaSource*。
- 不引入新第三方依赖进 Sample（ipc/ 目录仅 Win32 + C++17 STL）。
- 不动 `--sddl`/DACL 相关（客户端零 ACL 变更；服务端授权属部署项）。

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
