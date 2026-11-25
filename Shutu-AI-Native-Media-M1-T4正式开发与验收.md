# Shutu AI-Native Media — M1-T4 正式开发与验收

## 任务目标

执行 M1-T4：

**Named Pipe 控制通道、安全身份验证、真实双进程视频帧传输与性能评估。**

当前代码基线：`1785226`

本次授权：允许在任务通过验收后，提交代码并正常推送 `origin/main`。不得 force push，不得覆盖其他人的提交。

## 1. 前置检查

读取：

- `AGENTS.md`
- `docs/ARCHITECTURE_BASELINE.md`
- `docs/tasks/M1_TASKS.md`
- `docs/tasks/TASK_DEPENDENCIES.md`
- `docs/adr/ADR-012-cross-session-ipc-and-frame-carrier-v1.0.md`
- `docs/TECH_DEBT.md`
- `contracts/ipc/frame-envelope-v0.1-draft.md`
- M0-T4、M1-T2、M1-T3 的证据索引及相关源码

确认 G0=GO，M1-T1/T3 已完成，M1-T4 已解锁。

## 2. 契约接入检查

使用 M1-T3 的 FrameEnvelope v1，不重新发明另一套帧头。

首先解决以下设计问题：

1. 明确 Session/Track 身份如何绑定到经过认证的连接。
2. 明确 PTS 使用的时钟基准、跨进程时间测量方法。
3. 明确连接重建后的 generation/seq 语义和重放保护。
4. 明确每条控制消息与视频帧消息的类型、长度及最大允许值。
5. 明确完整 payload 的接收和验证规则，禁止只验证 96B 头部。
6. 对任何涉及冻结契约变化的提议，先完成兼容性评审。

如果需要变更 96B 头结构，先提出契约修订方案并说明 golden vectors 迁移影响，不得静默修改协议。

## 3. Named Pipe 实现

在 `runtime/device-bridge/` 实现：

- Runtime 侧 Named Pipe 服务端。
- 独立进程客户端。
- 控制消息：HELLO、HELLO_ACK、HEARTBEAT、FORMAT_ANNOUNCE、HEALTH、SHUTDOWN。
- FrameEnvelope + 完整视频 payload 的消息传输。
- 版本协商、长度检查、限速、心跳、断线与重连。
- 有界发送/接收队列和明确的丢帧策略。
- 可观测的连接状态、错误码、吞吐及资源使用指标。

控制消息和帧消息必须能可靠区分。

禁止无限等待、无限缓冲和未验证的大块内存分配。

## 4. 安全验证 — P1-1

依据 ADR-012 进行安全实现与测试，并增加：

1. 测试 FrameServer per-service SID 和 LocalService SID 的实际 DACL 授权效果。
2. 注意 `FILE_GENERIC_WRITE` 包含 `FILE_CREATE_PIPE_INSTANCE`；验证最小权限位组合，不得直接把 GRGW 视为最小授权。
3. 使用 `FILE_FLAG_FIRST_PIPE_INSTANCE` 验证管道名抢占防护。
4. 使用 `PIPE_REJECT_REMOTE_CLIENTS` 验证远程连接被拒。
5. 对未授权 SID、其他 LocalService 进程、其他 Windows 用户及伪造服务器进行负向测试。
6. 验证服务端进程身份、应用层握手以及会话绑定。
7. 随机 challenge 不得只是可被任意客户端原样回显的身份凭据；必须说明握手提供何种安全保证，并由操作系统身份验证承担正确的信任边界。
8. 验证不合法长度、版本、消息类型、重放和错误顺序均 fail-closed。

如最小权限调整需要修订 ADR-012，提交明确的 ADR 变更记录，不得隐式偏离原决策。

真实 Frame Server 身份测试若需临时系统操作，必须遵循 SYS_CHANGE 逐项授权并完整回滚。

## 5. 异步 I/O 安全 — P1-2

禁止复制 M0-T4 PoC 中的 `CancelIo` 实现。

产品实现必须：

- 对独立异步 I/O 使用独立的 OVERLAPPED 生命周期管理。
- 采用 `CancelIoEx` 精确取消目标请求。
- 等待并确认 I/O 实际完成或取消完成后再释放相关资源。
- 正确处理取消请求与正常完成同时发生的竞争。
- 覆盖连接、读、写、超时、关闭、重连等状态转换。

自动化测试至少涵盖：

- 超时瞬间连接完成。
- 超时瞬间数据到达。
- 取消请求后正常完成。
- 重复取消。
- 服务端和客户端同时关闭。
- 大量连接/断开循环。
- 句柄泄漏及线程退出断言。

## 6. 实际媒体帧传输 — P1-3

必须使用两个独立 Windows 进程进行测试，不允许用单进程 Mock 替代。

测试必须传输真实字节数的帧 payload，而不是只发送帧头或虚构长度的占位消息。

帧数据可由确定性测试图案生成；至少验证接收端：

- 完整 payload 长度。
- 真实帧内容完整性。
- PixelFormat、stride、offset。
- seq/generation 与帧丢弃情况。
- PTS 和时间戳语义。
- 断线重连后旧代际帧的拒绝行为。

### 性能矩阵

执行全部四个组合：

| 格式 | 分辨率 | 帧率 | 理论有效载荷 |
|---|---|---|---|
| NV12 | 1280×720 | 30 | 41.5 MB/s |
| NV12 | 1920×1080 | 30 | 93.3 MB/s |
| BGRA | 1280×720 | 30 | 110.6 MB/s |
| BGRA | 1920×1080 | 30 | 248.8 MB/s |

说明：上述为十进制 MB/s、不含协议与 IPC 开销。

每组必须采集：

- 实际吞吐 MB/s。
- 生产与接收 FPS。
- 丢帧数及比例。
- p50/p95/p99 传输延迟。
- CPU 占用增量。
- 进程内存及队列积压峰值。
- 背压与慢消费者表现。
- 断线重连行为。
- 采样时长、预热时间、Windows Build、CPU 和构建模式。

正式测试前定义达标阈值及计时方法，不能在看到结果后修改标准。

Debug 与 Release 性能分开记录；生产适用性以 Release 实测为主要依据。

## 7. 性能判定边界

输出：

`PIPE_CARRIER=GO/HOLD/NO_GO`

- GO：四种格式均达到预先约定的传输侧验收条件。
- HOLD：数据不完整、测试条件不满足或关键安全测试未完成。
- NO_GO：真实测试证明 Named Pipe 不满足要求。

M1-T4 的 Rust 双进程测试不代表 MediaSource / Frame Server 已经通过。

P1-3 必须保留 M1-T5 的设备消费端验证要求，不能仅凭 Rust 双进程测试就宣告整个端到端性能问题 CLOSED。

如果 Pipe 不达标，必须记录失败事实并依 ADR-012 提出新 ADR；未经新决策，不得实施 Global Section、共享内存 Ring 或特权 Broker。

## 8. 本次禁止事项

- 不开发或修改 Windows VirtualCamera MediaSource 产品实现（属于 M1-T5）。
- 不安装驱动、不启用 TESTSIGNING、不修改系统安全策略。
- 不默认安装服务或创建 LocalService 计划任务；确有必要须事先逐项获得 SYS_CHANGE 授权。
- 不使用 AI 模型、云端数据传输或未经许可的真实摄像头内容。
- 不降低 FrameEnvelope 或技术债验收标准。
- 不自动执行 M1-T5。
- 不修改 G0=GO 或提前放行 G1。

## 9. 交付物

- `runtime/device-bridge/` Pipe 实现。
- `contracts/ipc/control-v0.1` 控制消息契约。
- 独立客户端测试程序。
- `tests/contract/`、`tests/security/` 和性能测试。
- `docs/threat-model.md` 更新。
- `docs/TECH_DEBT.md` 状态及验证证据。
- `perf.json` 四格式性能矩阵。
- `security-checklist.md`。
- G1 run 九文件、manifest、SHA-256 完整性校验。
- 任务状态、证据索引、SBOM（若新增依赖）的同步更新。

必须执行：

- cargo fmt --check
- cargo clippy -D warnings
- cargo test
- M1-T4 全部真实跨进程测试
- 38 项任务一致性检查
- 证据 run verify

### Git 授权

如任务验收通过且没有未经授权的系统变更，可创建任务提交并正常推送 `origin/main`。

推送前确认工作树与远端状态，无意外变更、无敏感媒体内容、无历史证据覆盖。推送后验证本地与远端 HEAD 一致。

## 10. 最终报告

TASK=M1-T4

STATUS=PASS/HOLD/FAIL

CONTROL_PIPE=PASS/FAIL

SECURITY=PASS/HOLD/FAIL

P1_1=OPEN/FIXED/CLOSED

P1_2=OPEN/FIXED/CLOSED

P1_3=OPEN/FIXED/CLOSED

CROSS_PROCESS=PASS/FAIL

FRAME_PAYLOAD=PASS/FAIL

PIPE_CARRIER=GO/HOLD/NO_GO

PERF_MATRIX=通过/总数

TESTS=通过/总数

EVIDENCE_RUN_ID=...

GIT_COMMIT=...

REMOTE_SYNC=PASS/FAIL

NEXT_TASK=M1-T5（仅在承载 GO 且满足 M1-T5 前置条件时）

**完成后停止，不自动执行 M1-T5。**