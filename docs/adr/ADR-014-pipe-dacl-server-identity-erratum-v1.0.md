# ADR-014 · 管道 DACL 配方勘误与服务端自授权（ADR-012 S2 修订；U1 判定）

> **状态**：Accepted（2026-11-24，用户确认；依据 M1-T6 run `G1-20261116-155907-4428` 的真机取证）；**v1.1 补充（2026-11-28）：§2.2 U3 与 §3 D4「未验证部分」的后续真机验证已取得，见 §7（D1–D4 决策内容不变）**
> **影响范围**：ADR-012 §2.2（U1 判定）与 §3 D3（S1/S2 的 DACL 配方表述）；`runtime/device-bridge/src/server.rs`（启动同步自检，已实现并测试）；生产者的 `--sddl` 部署配方；`docs/TECH_DEBT.md`（P1-1 / P1-4 / P2-4）；架构基线 v1.0 **文件零改动**
> **修订性质**：对既有 ADR 配方的修订；**不降低任何安全门槛**（新增启动自检，并给出比 ADR-012 当时更紧的 DACL 主体）
> **取代**：无

## 1. 背景

ADR-012 D3-S2 规定管道 DACL 为「`D:P` + 仅一条 `(A;;GRGW;;;<service-identity>)`」，并在 U1 中留下待实测项：`NT SERVICE\FrameServer`（per-service SID）能否替代 `S-1-5-19` 作为 DACL 主体。M1-T5 的真机运行使用了非最小配置 `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)` 并登记于 P1-1。

M1-T6 的故障注入（goal §5.4「模拟 Pipe 断线……服务启动延迟」）暴露出一个此前无人发现的现象：生产者在**首个会话结束后再也无法接受新连接**，客户端持续 `err=2`（管道不存在）而生产者仍在推帧。追查发现这与 ADR-012 S2 的配方本身有关，因此需要一份决策记录来勘误配方并判定 U1。

## 2. 事实基础

### 2.1 已验证事实（run `G1-20261116-155907-4428`）

| # | 事实 | 来源 |
|---|---|---|
| V1 | 显式保护 DACL 只授客户端身份时，服务端创建**首实例之后**的实例得 `CreateNamedPipeW` ACCESS_DENIED（win32 error 5）；首实例（新建命名空间对象）不受影响 | 真机：`logs/producer-err5-storm-41728.stderr.log`（2508 行 error 5）、`logs/producer-legacy-dacl-neg.stderr.log`；单元测试 `startup_fails_fast_when_dacl_lacks_server_create_instance` |
| V2 | 内核按新实例句柄申请的**完整**权限校验（`PIPE_ACCESS_DUPLEX` ⇒ GENERIC_READ\|GENERIC_WRITE）；服务端自身 SID **仅**得 `0x4`（FILE_CREATE_PIPE_INSTANCE）**不够**，需 GRGW | 真机：`(A;;0x4;;;<SID>)` 变体自检仍报 error 5；单元测试 `server_ace_with_create_instance_bit_alone_is_not_enough`、`protected_dacl_with_server_ace_serves_session_churn` |
| V3 | 「M1-T5 部署 DACL + 服务端自身 SID 的 GRGW ACE」可部署：同一生产者进程先后服务 7 个会话（sessions_total=7，delivered=49879，rejected_total=0） | `logs/producer-29744-bu-sddl-exit.json`（注：该次运行另含一条违规的 BU 授权，见 decision.md 纠错 1）；合规配置复验 `logs/dacl-deploy-chrome-real-frames.txt` |
| V4 | **U1 成立**：DACL = `D:P(A;;GRGW;;;<FrameServer per-service SID>)(A;;GRGW;;;<server SID>)` 时，Frame Server 内的源实例接入并交付真实帧 | `logs/dacl-service-sid-chrome-real-frames.txt`（SMPTE 像素签名；DLL 的 1s 陈旧门保证像素即「1 秒内有新帧」） |
| V5 | 自检探针若在真实管道名上「建一个实例再丢弃」，会被处于重连循环的客户端撞上（约 1/8：客户端连上随即被关闭的实例，写 HELLO 得 ERROR_NO_DATA 后退出） | 集成测试 `perf_scenarios` 修复前 10 轮挂 2 轮；改为独立探针管道名后 30/30（`logs/perf_scenarios-flake-x30.txt`） |
| V6 | SDDL 中 `FILE_CREATE_PIPE_INSTANCE` 无双字母助记符（`AD`/`RD` 解析失败），须写十六进制 `0x4` | `logs/sddl-create-instance-probe.txt` |
| V7 | 历史追溯：11-17 17:53「首会话握手超时后立刻 err=2 风暴」与 11-24 的现象同源 | `logs/trace-day2-1532-shutu_vcam_trace.log` |

### 2.2 未验证假设

| # | 假设 | 处置 |
|---|---|---|
| U1 | per-service SID 之外的 Windows 账户（跨用户）与非 Frame Server 的 LocalService 进程被 DACL 拒绝 | 由访问检查语义与 M0-T4 PoC（「DACL 不授即拒」）推断，**本机未实测**（单一可交互账户）；P1-1 保持 OPEN，复评触发=多账户环境 |
| U2 | 「服务端自身需 GRGW」的行为在其他 Windows 版本上一致 | 仅在 Windows 11 25H2 Build 26200.9974 上实测；自检失败时的错误信息已写明所需 ACE |
| U3 | 服务端映像名核验（S3-1）在部署拓扑下生效 | **不成立**：11-24 的 10 次连接全部走 fail-open（`OpenProcess` err=5），原因未调查 → P2-4 |

## 3. 决策

### D1 · DACL 必须包含服务端自身身份的 GRGW ACE（Accepted）

- 部署配方修订为：`D:P(A;;GRGW;;;<client identity>)(A;;GRGW;;;<server identity SID>)`。
- `<client identity>` 取 U1 判定的更紧者：**`NT SERVICE\FrameServer`（per-service SID）**；`S-1-5-19` 仅作为回退（V7 of ADR-012：SERVICE_SID_TYPE = UNRESTRICTED 的环境才可用 per-service SID）。
- 仍然禁止：Everyone / NULL SID / ANONYMOUS / Authenticated Users / **Users 组**（`BU`）补位——M1-T6 中曾出现过一次违规使用，已撤销并记录（run decision.md 纠错 1）。

### D2 · 服务端启动即同步自检（已实现）

- `spawn_server` 同步完成「首实例创建（名称被抢占 ⇒ 拒绝启动，ADR-012 S3）+ DACL 自检」；失败直接返回调用方，不进入后台任务。理由：后台失败会被调用方「等首会话」的循环掩盖成一句不相干的超时（真机实证）。
- 自检使用**独立的探针管道名 + 同一 SDDL**，不在真实管道上建后即丢（V5）。
- 自检失败即拒绝启动：没有该权限的服务端在首个会话后必然失聪，继续运行只会给不存在的监听推帧。

### D3 · 默认部署 DACL 采用 per-service SID 变体（Accepted）

- 依据 V4。收益：不再放行同机其他以 LocalService 运行的进程/计划任务（ADR-012 S1 所述风险）。
- 约束：应用层握手仍为强制附加层，不因 DACL 收紧而放宽。

### D4 · 生产者须让 Frame Server 身份能读取自己的映像名（Accepted，2026-11-24 用户确认）

- **事实 V8**：ADR-012 S3 要求客户端「以 `GetNamedPipeServerProcessId` 校验服务端 PID 并验证其映像路径」。该核验能否生效取决于**生产者进程的 DACL**：bash（MSYS）启动的进程 DACL 含 `(A;;0x1000;;;AU)`，LocalService 可 `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`；由 cmd / PowerShell / 安装器 / 计划任务启动（令牌默认 DACL：本人、Administrators、SYSTEM）则被拒 ⇒ DLL 走 fail-open 分支（run decision.md「R1 / P2-4 根因定位」，`logs/proc-sd-launch-method.txt`）。**即默认部署下 S3 的客户端映像核验是失效的**，早期 run 的「verified」是 MSYS 启动方式的巧合。
- **决策**：`spawn_server` 在给出显式 `--sddl` 时，对**自身进程**的 DACL 追加 allow-ACE，为该 SDDL 中出现的每个 SID 授予且仅授予 `PROCESS_QUERY_LIMITED_INFORMATION`（0x1000）；已存在则不重复。仅修改自己的进程 DACL（`SetSecurityInfo(GetCurrentProcess())`），不触碰任何其他对象；不新增任何 SID（授予对象 = 管道 DACL 已授权的客户端身份集合）。
- **边界**：这只让 S3 的核验*可以*生效；核验逻辑本身（`TryOpenPipe`）不变。未给出 `--sddl`（仅测试允许的默认 DACL）时不做修改。
- **未验证部分**：「Frame Server 内核验确实由 fail-open 转为 verified」需要 trace 开启 + 提权捞取的真机证据（截至接受时尚未取得，见 run decision.md）。

## 4. 挂接项

- `docs/TECH_DEBT.md`：**P1-4**（本 ADR 的事实与修复；2026-11-24 用户接受本 ADR 后 CLOSED）、**P1-1**（U1 实测通过；跨用户负向未测，OPEN）、**P2-4**（映像核验 fail-open：根因已定位，按 D4 修复）。
- 后续任务约束：M2 的安装器/服务化部署须按 D1 生成 DACL（服务端身份 = 安装时确定的服务账户/用户 SID）；修改 `--sddl` 的默认值属部署配置变更，随安装器任务走 SYS_CHANGE。

## 5. 对基线的影响与变更控制

- 架构基线 v1.0 文件零改动（SHA-256 pin 不变）。
- 修订的是 ADR-012 §3 D3 S2 的**配方文本**与 §2.2 U1 的状态；ADR-012 文件按其 README 的生命周期规则不改写，由本 ADR 记录修订。

## 6. 后果

- **正面**：部署配方首次可部署；长寿命生产者可在会话结束后继续接受连接（故障恢复不再依赖重启生产者）；最小授权收紧到单一服务 SID；配置错误启动即暴露。
- **代价**：部署多一个必须正确配置的要素（服务端身份 SID）；per-service SID 变体只在 SERVICE_SID_TYPE = UNRESTRICTED 的环境验证过。
- **新增约束**：任何改变管道创建方式或 DACL 的改动都必须保持 `startup_fails_fast_when_dacl_lacks_server_create_instance` 等 4 项测试通过，并在真机重跑 `staging/launch-producer-multisession.ps1 -DaclVariant legacy` 的负向对照。

## 7. 后续验证记录（v1.1 补充，2026-11-28，M1-T6-R2 T1 补录）

本节补录 §2.2 U3 与 §3 D4「未验证部分」的后续验证结果；**D1–D4 决策内容不变**（按 ADR 生命周期以追加节记录，不回写原决策文本）。

| 项 | 补录时的状态 | 现状与证据 |
|---|---|---|
| §2.2 U3「服务端映像名核验（S3-1）在部署拓扑下生效」 | 当时记录为**不成立**（11-24 的 10 次连接全部 fail-open，`OpenProcess` err=5）→ 转 P2-4 | **已验证生效（2026-11-25/26）**。根因已定位并按 D4 修复：生产者进程 DACL 取决于启动方式（本 ADR §3 D4 事实 V8）；D4 自授权部署后，核验在 Frame Server 内实际生效——`open: OK verified`：2026-11-25 14:55 svchost 15912 会话 `pid=36924`（delivered=844、denied=0）；2026-11-26 16:28 svchost 38320 会话 `pid=20744`（denied=0、corrupt=0、invalid=0）。证据：run `G1-20261116-155907-4428` `logs/trace-final-p224-shutu_vcam_trace.log`、`logs/trace-final-05c5f040-shutu_vcam_trace.log`。TECH_DEBT P2-4 → CLOSED（2026-11-25） |
| §3 D4「未验证部分」（核验由 fail-open 转 verified 的真机证据） | 截至接受时（2026-11-24）尚未取得 | **已取得**（同上；生产者侧进程 DACL 自授权已先行真机验证：`logs/p24-fix-verify-producer-dacl.txt`，commit 8c9f345） |
