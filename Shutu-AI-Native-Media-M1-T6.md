# Shutu AI-Native Media — M1-T6 正式开发与验收

## 目标

执行 M1-T6：Rust/GStreamer → Device Bridge → Windows MediaSource → 真实消费应用的完整视频链路，以及多消费者、用户切换、故障恢复和重复安装卸载测试。

当前 Git 基线：`b2c03a7`

本次允许完成任务范围内的代码开发、测试、文档与证据更新，并在全部验收通过后正常 commit/push 至 `origin/main`。

不授权自动执行 M1-T7、M1-T8，亦不授权任何未经逐项确认的 Windows 系统状态变更。

## 1. 前置门禁

读取 `AGENTS.md`、架构基线、M1_TASKS、MASTER_TASK_PLAN、TASK_DEPENDENCIES、ADR-012、ADR-013、TECH_DEBT、M1-T5 DIFF_NOTES 和 run `G1-20261115-151457-d414`。

确认 G0=GO、M1-T2/T3/T4/T5 已完成。

先完成一项源码可重建性检查：

- 在全新目录获取固定 SHA 的 Microsoft Windows-Camera Sample。
- 将 M1-T5 的全部修改转化为版本化 Patch，并提供可重复应用脚本。
- Patch 应用结果与 M1-T5 交付源码在语义及必要内容上对应。
- 验证从干净克隆构建 C++ 测试、MediaSource DLL 及所需安装工具。
- 检查第二次运行 Patch 脚本是否幂等，不得覆盖未提交的人工修改。

若无法从仓库恢复同样的交付内容，标记 `SOURCE_REPRODUCIBILITY=FAIL`，停止后续真机部署，先修复此问题。

## 2. 真实端到端视频链路

必须验证：

`GStreamer videotestsrc → appsink → Rust Device Bridge → Named Pipe → C++ IpcFrameInput → FrameStage → MF Sample → Windows Camera`

不能以现有 `pipe-server` 独立生成的模拟字节帧替代 GStreamer 真实管线。

使用 1280×720、NV12、30fps，记录每层的：

- 输入、接收、复制、呈现帧数；
- seq、generation、PTS/duration；
- 实际分辨率、stride/offset；
- 帧内容识别标记；
- 丢帧、重复帧、占位帧；
- 延迟及错误。

现有 M1-T5 为 640×480 的 Sample 冒烟路径。必须建立 720p 实际协商能力，不能只修改发送端宽高字段。

如果端到端联调确实需要扩展 gst-adapter，但超出 M1-T6 允许修改范围，先提出最小范围调整和依据，不得静默扩大任务。

## 3. Windows Camera 稳定性 — KI-G0-1

完整复测之前的 `0xA00F4241 CameraSwitchFailed`。

至少完成 10 轮物理摄像头与 Shutu Virtual Camera 切换。

记录每轮的：

- 设备打开结果；
- 首帧时间；
- 实际呈现画面；
- 切换后的 frameCount；
- 停止与恢复状态；
- Frame Server / MediaSource / 应用错误。

关闭条件：

A. 连续至少 10 轮稳定切换，且无持久错误；或

B. 故障可复现、已定位到明确责任域，并有可验证的根因归类及后续处置。

不得把错误简单归因为 Windows Camera 本身。

## 4. 同一虚拟设备多消费者 — KI-G0-2

同时打开 Windows Camera 与 Chrome 或 OBS，二者必须选择同一个 Shutu Virtual Camera 设备实例。

验证：

- 两个独立进程均实际接收并显示视频。
- 双方帧数同时单调增长。
- Frame Server 无未处理错误。
- 关闭其中一个消费者不影响另一个。
- 设备移除时，双方呈现合理的终止状态，Chrome track ENDED 语义可核查。
- 重注册和恢复行为符合记录的生命周期设计。

不同物理摄像头与虚拟摄像头并发不算通过。

如果出现独占冲突，应先保留证据并定位，再根据 KI-G0-2 的原始关闭标准给出 PASS/HOLD，不能降低验收条件。

## 5. 故障注入与自动恢复

执行：

1. Rust Runtime 正常运行时稳定输出。
2. 杀掉 Runtime，检查设备注册保持、占位帧出现、Frame Server 不崩溃。
3. 重启 Runtime，检查无需重新安装虚拟设备即可恢复真实画面。
4. 模拟 Pipe 断线、握手超时、错误 generation/seq、服务启动延迟。
5. 验证启动后第一次连接不会重现 M1-T5 `now_=0` 缺陷。
6. 验证默认 SDDL 未授权时明确 fail-closed，正确部署后 LocalService 可以接入。

记录故障发现到降级、重连、首帧恢复的真实时间，不允许仅记录“恢复成功”。

不得将连续重连掩盖的首连失败当成正常行为。

## 6. 性能、回调与时间戳

验证 720p30 ≥30 秒基础稳定性，至少记录：

- 真实应用收到的 FPS。
- GStreamer 到 MF、MF 到应用的帧数关系。
- p50/p95/p99 延迟。
- MF RequestSample 执行耗时。
- FrameStage 互斥锁等待时间及复制时间。
- CPU 与内存峰值、队列深度、丢帧数量。

对当前 FrameStage 持锁复制进行压力测试。

如果可能突破 10ms 回调预算，修正设计，重新进行性能与竞争测试。不能把超预算后的报警当作严格的阻塞上限。

检查 MF `SetSampleTime` 与 FrameEnvelope PTS 使用的不同时间基准，确保不会产生错误时域映射。

NFR-01 的 30 分钟持续测试和 NFR-03 的应用级 p95≤150ms，由 M1-T8 Gate 正式汇总；本任务如执行了长窗，应保留可复用证据，但不直接宣布 G1=GO。

## 7. 用户切换、格式与安装生命周期

- 实测 Windows 用户 Session 切换；如环境只有一个账户，记录环境限制和未验证项，不冒充跨用户验证。
- 补测 P1-1 的 FrameServer per-service SID 与 LocalService SID 权限差异，以及跨 Windows 用户拒绝行为。
- 测试 1280×720 → 640×360 格式变更，明确重协商成功或安全拒绝。
- 注册、使用、注销至少三轮。
- 检查 COM 注册、文件目录、设备实例、Frame Server、子进程、计划任务、Pipe 及日志残留。
- 所有需要 UAC、设备或服务变更的操作必须先逐项获得 SYS_CHANGE 授权，并保留执行及回滚结果。

禁止驱动测试签名、TESTSIGNING、安全策略修改和未获批准的特权 Broker。

## 8. 诊断与安全

- 诊断 Trace 改为默认关闭、显式开启。
- Trace 仅记录元数据，禁止保存原始帧或敏感令牌。
- 验证常规运行不写入诊断日志。
- 审查 P2-1 HELLO 认证残余，保持 OPEN；不得把普通 nonce 回显描述为具备共享密钥认证。
- P1-2/P1-3 保持已有 CLOSED 证据链；如本次出现新问题另行登记。
- P1-1 只能在剩余真实身份测试满足关闭条件后标为 CLOSED。

## 9. 交付与证据

提交：

- 端到端联调实现及自动化测试。
- 可重复应用的 Sample Patch 和构建脚本。
- KI-G0-1、KI-G0-2 独立结论。
- `perf.json`、`test-results.json`。
- 带 Frame Server、设备及应用信息的 `device-enumeration.txt`。
- 故障注入时序。
- 必要的脱敏截图与显示内容确认。
- NFR-09 残留清单。
- `docs/TECH_DEBT.md`、平台文档及任务状态同步。
- 新 G1 run 九文件、manifest、SHA-256 完整性验证。

运行 Cargo fmt、Clippy、全部 Rust/C++ 测试、任务一致性检查及 run verify。

最终必须核查设备卸载、服务恢复、临时文件与进程清理，并证明系统回到执行前基线。

## 10. 最终报告格式

TASK=M1-T6

STATUS=PASS/HOLD/FAIL

SOURCE_REPRODUCIBILITY=PASS/FAIL

GST_TO_CAMERA=PASS/FAIL

APP_A_STABILITY=PASS/HOLD/FAIL

SAME_DEVICE_CONCURRENCY=PASS/HOLD/FAIL

KI_G0_1=CLOSED/OPEN

KI_G0_2=CLOSED/OPEN

KILL_RECOVERY=PASS/FAIL

FORMAT_NEGOTIATION=PASS/FAIL

USER_SWITCH=PASS/NOT_VERIFIED/FAIL

INSTALL_UNINSTALL=PASS/FAIL

CALLBACK_BUDGET=PASS/FAIL

SECURITY=PASS/HOLD/FAIL

ROLLBACK=PASS/FAIL

TESTS=通过/总数

EVIDENCE_RUN_ID=...

GIT_COMMIT=...

REMOTE_SYNC=PASS/FAIL

NEXT_TASK=M1-T7

未满足任一强制验收条件时不得标记 M1-T6 完成。

不得自动执行 M1-T7、M1-T8 或修改 G1 Gate 状态。