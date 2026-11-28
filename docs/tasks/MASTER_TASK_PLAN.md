# Shutu AI-Native Media — 开发任务总控计划

> **版本**：v1.2（2026-11-14 M1 任务体系修订，依据 ADR-012 + 用户方案 B 指令；v1.1 2026-11-11 验收修订依据 ADR-011；初版 v1.0 于 2026-11-10 规划）
> **事实来源**：`docs/ARCHITECTURE_BASELINE.md`（架构基线 v1.0，零改动）> 本文件 > 各里程碑任务文档 > AGENTS.md。任何冲突以基线为准。
> **文档族**：本文件（总控）｜`M0_TASKS.md`~`M6_TASKS.md`（任务明细）｜`TASK_DEPENDENCIES.md`（依赖与门禁）｜`ACCEPTANCE_MATRIX.md`（验收矩阵）｜`AGENTS.md`（Agent 执行规则）｜`docs/adr/`（变更决策）｜`docs/tasks/EVIDENCE_SPEC.md`（证据归档规范）。

## 1. 目标与范围声明

本计划将基线 §9 的 M0–M6 里程碑拆解为 **51 项原子任务**（v1.1 起新增 M5-T9，ADR-011），每项含 11 个必填字段（ID 与目标 / FR·ADR 追溯 / 前置依赖 / 文件范围 / 实施步骤 / 自动化测试 / 真实环境验收 / DoD / 风险与失败处理 / 测试证据 / 状态）。

**本次规划（2026-11-10）只建立了任务体系，未实现任何产品功能**。2026-11-11 验收修订（ADR-011，`PLANNING_GATE=GO`）后按门禁纪律开始执行；实时状态以 §3 注册表为准，所有技术结论在对应任务的真实环境验收完成前一律视为「待验证」。

## 2. 里程碑地图与门禁

```mermaid
graph LR
  M0[M0 环境与可行性验证<br/>7 任务 → G0] --> M1[M1 Rust/GStreamer 媒体基础<br/>8 任务 → G1]
  M1 --> M2[M2 统一音视频会话与音频验证<br/>7 任务 → G2]
  M2 --> M3[M3 AI 能力扩展<br/>9 任务 → G3]
  M3 --> M4[M4 AI-Native 统一能力<br/>6 任务 → G4]
  M4 --> M5[M5 Windows 产品化 Beta<br/>9 任务 → G5]
  M5 -.->|条件触发 + 用户批准| M6[M6 Linux/macOS + IM<br/>5 任务]
```

门禁语义、阻塞规则、任务级依赖表见 `TASK_DEPENDENCIES.md`（以其中 `BLOCKED_BY` 列为机器判读依据）。

## 3. 全量任务注册表（51 项）

> 状态更新规则见 §6。`AUTH` = 需授权门（当前 PENDING：M2-T6、M5-T9、M6-T2 内核分支）。可选任务未授权/未触发时记 `NOT_RUN`（ADR-011 D1），Gate 汇总任务为 AGGREGATE（报告必达，ADR-011 D2）。

| ID | 任务名称 | 前置依赖 | AUTH | 状态 |
|---|---|---|---|---|
| M0-T1 | 环境盘点脚本与工具链补齐 | — | — | 已完成（run G0-20261111-174257-8532） |
| M0-T2 | 官方 VirtualCamera Sample 构建/注册/卸载 | M0-T1 | — | 已完成（run G0-20261111-182351-1DB8） |
| M0-T3 | 双独立应用消费与生命周期验证 | M0-T2 | — | 已完成（run G0-20261113-201619-b4dc；App A 已知缺陷见 run decision.md） |
| M0-T4 | Frame Server 约束验证 + IPC 身份 PoC + R-02 决策 | M0-T2 | — | 已完成（run G0-20261112-191515-3C36） |
| M0-T5 | SysVAD 风险书面评估 | — | — | 已完成（run G0-20261111-212232-D720） |
| M0-T6 | contracts 骨架 + 证据基线设施 + adr 约定 | M0-T1 | — | 已完成（run G0-20261113-153144-57a0） |
| M0-T7 | **G0 Gate 汇总** | M0-T3/T4/T5/T6 | — | 已完成（run G0-20261113-223247-7bc7；**G0=GO 经用户确认 2026-11-13**，M1 解锁） |
| M1-T1 | Rust workspace + threat-model 初版 + SBOM 机制 | G0=GO | — | 已完成（run G1-20261113-230809-9e2c） |
| M1-T2 | testsrc→appsink 基础视频图 | M1-T1 | — | 已完成（run G1-20261114-085728-657b） |
| M1-T3 | 传输无关 FrameEnvelope + 帧缓冲抽象 + 契约测试（2026-11-14 重定义，ADR-012 方案 B） | M1-T1 | — | 已完成（run G1-20261114-104836-24c7） |
| M1-T4 | Named Pipe 控制通道 + 候选帧承载实测（P1-1/2/3） | M1-T1, M1-T3 | — | 已完成（run G1-20261114-152216-c04d；P1-3 复评 2026-11-14 关闭：PIPE_CARRIER_R=GO，run G1-20261114-161532-1e1b，ADR-013 v1.1 选项乙） |
| M1-T5 | MediaSource 接入已验证帧承载通道 | M0-T4, M1-T3, M1-T4 | — | 已完成（run G1-20261115-151457-d414；真机冒烟判据达成：Frame Server 消费 sessions_total=1/delivered=38，2026-11-16，完整回滚；时域缺陷真机定位修复） |
| M1-T6 | 端到端验证 + 多消费者/用户切换/重复装卸 | M1-T2/T3/T4/T5 | — | 已完成（2026-11-28，修订口径经用户确认；run G1-20261116-155907-4428 + G1-20261128-112614-5762）——历史 HOLD 判定保留在案（2026-11-24 判定 / 2026-11-28 R2 整改轮，未删改）；12 项修订口径清单全部 PASS 或带在册残余 PASS（USER_SWITCH=NOT_VERIFIED 环境受限、P1-1 残余 OPEN，均随完成申请经用户确认）；端到端 720p30 真机贯通、故障注入/恢复、源码可重建性、安装生命周期 PASS（3 轮）；KI-G0-1 CLOSED；KI-G0-2 = 非阻塞已知兼容性限制（OPEN 保持）；P2-2 / P2-4 CLOSED；详见 M1_TASKS M1-T6 字段 11 |
| M1-T7 | 物理摄像头输入接入 | M1-T6 | — | 已完成（2026-11-28，run G1-20261128-181357-2bdc；基线 v1.1 口径）——发现/采集/贯通/切换/授权/撤销/降级九项演练全 PASS（真帧=运动差分+内容双判定）；在册 P2-7（退出挂起，不阻塞）；M1-T8 仍为独立 G1 长窗验收；详见 M1_TASKS M1-T7 字段 11 |
| M1-T8 | **G1 Gate 汇总**（NFR-01/03/07 初步） | M1-T6, M1-T7 | — | 未开始 |
| M2-T1 | Session/Track/Clock/Event/Policy 契约 v0.1 冻结 | G1=GO | — | 未开始 |
| M2-T2 | 物理麦克风捕获 + PCM + 同步测试源 | M2-T1 | — | 未开始 |
| M2-T3 | Track A 音频桥接 + NFR-02 | M2-T2 | — | 未开始 |
| M2-T4 | 音视频同 Session + NFR-04/05 | M2-T3 | — | 未开始 |
| M2-T5 | 鲁棒性矩阵 + 权限撤销（NFR-08 初版） | M2-T4 | — | 未开始 |
| M2-T6 | SysVAD Track B PoC（**可选**） | M0-T5 + 授权 | **AUTH·PENDING** | 未开始（未授权时记 NOT_RUN，不阻塞 G2） |
| M2-T7 | **G2 Gate 汇总** + Track B 显式结论 | M2-T4/T5；M2-T6 终态（AGG） | — | 未开始 |
| M3-T1 | 本地视频效果节点 | G2=GO | — | 未开始 |
| M3-T2 | 本地音频效果节点 | M3-T1 | — | 未开始 |
| M3-T3 | ai-adapter（Manifest/授权/取消/超时/健康/降级） | M3-T1 | — | 未开始 |
| M3-T4 | 本地 VAD/ASR 字幕语义事件 | M3-T3 | — | 未开始 |
| M3-T5 | AI 音频替换 Output Track | M3-T2, M3-T3 | — | 未开始 |
| M3-T6 | 双 Provider A/B harness（NFR-10） | M3-T4 | — | 未开始 |
| M3-T7 | 故障注入 + 撤销 + 安全测试（NFR-06/07/08） | M3-T5, M3-T6 | — | 未开始 |
| M3-T8 | 多 AI 节点串联（FR-004） | M3-T1/T2/T3 | — | 未开始 |
| M3-T9 | **G3 Gate 汇总** | M3-T7, M3-T8 | — | 未开始 |
| M4-T1 | Capability/Policy/Event 契约 v0.2 | G3=GO | — | 未开始 |
| M4-T2 | 稀疏视频采样 + 语义事件 + 防注入 | M4-T1 | — | 未开始 |
| M4-T3 | Generated Video Track + 来源元数据 | M4-T1 | — | 未开始 |
| M4-T4 | A+V 关联时间轴 + 过期帧丢弃 | M4-T2, M4-T3 | — | 未开始 |
| M4-T5 | 「单模型替代多节点」mock 集成测试 | M4-T4 | — | 未开始 |
| M4-T6 | **G4 Gate 汇总** | M4-T5 | — | 未开始 |
| M5-T1 | Control GUI | G4=GO | — | 未开始 |
| M5-T2 | 安装/升级/卸载/回滚 + uninstall-verify | M5-T1 | — | 未开始 |
| M5-T3 | 版本固化/SHA-256/SBOM 封版/签名计划（只成文） | M5-T2 | — | 未开始 |
| M5-T4 | 应用兼容性矩阵 | M5-T2 | — | 未开始 |
| M5-T5 | Release Evidence（NFR-06~09 全量）+ 清洁镜像 | M5-T2 | — | 未开始 |
| M5-T6 | 音频交付形态决策 | M5-T3；M5-T9 终态（AGG） | — | 未开始 |
| M5-T7 | threat-model 完整化 + 安全审查 | M5-T5 | — | 未开始 |
| M5-T8 | **G5 Gate 汇总**（判定声明 L1/L2） | M5-T4/T5/T6/T7；M5-T9 终态（AGG） | — | 未开始 |
| M5-T9 | 执行代码签名/驱动签名（**条件触发**） | M5-T3 + 授权 | **AUTH·PENDING** | 未开始（未触发/未授权时记 NOT_RUN，不阻塞 G5） |
| M6-T1 | OS Adapter 契约评审 v1 | G5=GO + 用户批准 | — | 未开始 |
| M6-T2 | Linux PipeWire spike | M6-T1 + 用户批准 | — | 未开始 |
| M6-T3 | macOS CoreMediaIO/Core Audio spike | M6-T1 + 用户批准 | — | 未开始 |
| M6-T4 | LiveKit/WebRTC 消费者 spike | M6-T1 + 用户批准 | — | 未开始 |
| M6-T5 | AI-Native IM 集成评估报告 | M6-T2/T3/T4 | — | 未开始 |

**状态统计**：未开始 37（M1-T8 及 M2–M6 全部）｜ 进行中 0 ｜ HOLD 0 ｜ 已完成 14（M0-T1~T7 + M1-T1~T7）｜ 门禁：**G0=GO**；**G1 未放行**（M1-T8 独立长窗验收待用户指令）；M2–M6 BLOCKED｜ 门禁：**G0=GO（2026-11-13 用户确认）**，M2–M6 BLOCKED（G1–G5 未 GO）｜ AUTH·PENDING（不阻塞主线 Gate）M2-T6、M5-T9——未授权时记 NOT_RUN（ADR-011）。

## 4. 当前环境登记（2026-11-10 规划期探测；2026-11-11 工具链补齐后更新）

> 正式来源以 M0-T1 生成的 `environment.json` 为准；下表为规划期快照，供 M0-T1 对照。
> **探测误报修正（2026-11-11）**：早前「VS C++ 工具链未检测到」系 vswhere 探测参数错误导致的**误报**——本机实际存在 VS 2022 与 VS 2026 两套完整 BuildTools（cl.exe 编译验证可用）。该修正作为环境探测方法论教训记入 M0-T1 参考输入。

**已具备**：

| 项 | 值 | 满足的门槛 |
|---|---|---|
| OS | Windows 11 家庭中文版 25H2，Build 26200.9711 | ≥22000（MFCreateVirtualCamera 门槛，§2.1）✅ |
| git | 2.56.0.windows.4 | 版本控制 ✅ |
| Rust | 1.95.0（msvc host，2026-11-11 链接验证通过） | ADR-001 工具链 ✅ |
| Windows SDK | 10.0.26100.0 / 10.0.22621.0 | VirtualCamera Sample 构建 ✅ |
| VS C++ 工具链 | VS 2022 BuildTools 17.14（MSVC v143 14.44）+ VS 2026 BuildTools 18.9（v145）+ CMake 4.2.3（2026-11-11 确认，探测误报修正） | M0-T2 C++ 编译、Rust msvc 链接 ✅ |
| GStreamer | 1.28.3 MSVC x86_64（`C:\gstreamer\1.0\msvc_x86_64`，2026-11-11 经用户确认安装，SHA256 校验通过） | M1-T2 起管线任务 ✅ |
| Python | 3.14.7 | 可选外部 Worker（§6.2）预留 ✅ |
| 硬件 | Intel Ultra 7 255H / Arc 140T 16GB / 31.4GB RAM / 298GB 可用 | 满足开发与 CPU 基线 ✅ |

**缺口（M0-T1 处理）**：

| 缺口 | 影响 | 处置 |
|---|---|---|
| WDK 未安装 | 仅影响 Track B（M2-T6） | 符合预期：不装；驱动工作仅在授权隔离测试机（本机为家庭版，不承担驱动测试签名） |
| 无第二台隔离驱动测试机（待确认） | M2-T6 只能 HOLD；Track B 书面推进 | M0-T1 探测确认；M0-T5 输出测试机策略 |
| 待现场确认项 | 物理摄像头/麦克风在位性与隐私权限、GPU 驱动版本（R-07）、安全软件/VPN/管控（R-11）、多用户账户可建性（§5.1-7） | 全部记入 `environment.json`（M0-T1） |

## 5. 执行规则（浓缩；完整版见 AGENTS.md）

1. **只做当前 Gate 的任务**：G(k) 未 GO 之前，M(k+1) 全部任务 BLOCKED；跨 Gate 改动须书面理由（§14.1）。
2. **选择任务**：按 `TASK_DEPENDENCIES.md` 任务边表，选 `BLOCKED_BY` 全部满足且非 AUTH-PENDING 的任务。
3. **执行与证据**：按任务文档 11 字段执行；证据写入 `artifacts/<gate>/<run-id>/`（九文件，§10.3）；**Mock/CI 通过 ≠ 真机验证**。
4. **授权红线**：驱动安装、测试签名、安全策略变化一律走 `AUTH_REQUIRED` 登记表；PENDING 不得启动（§14.1、ADR-004）。
5. **汇报（AGGREGATE，报告必达）**：每个 Gate 汇总任务在上游到达任意终态（已完成/HOLD/STOP/BLOCKED/NOT_RUN）时**必须产出** §14.2 十字段报告；`STATUS=GO ⇔ 全部强制条件通过`，判定经用户确认；G5 = GO 必须声明交付等级 `GO(LEVEL=L1|L2)`（ADR-011 D2/D4）。
6. **SYS_CHANGE**：虚拟设备注册/注销、系统服务安装/重启、开发工具安装、PATH/环境变量修改，执行前须向用户单次确认（操作内容、影响范围、回滚方法），并写入该 run `decision.md` 的 `system_changes[]` 与 `environment.json` 增量（ADR-011 D6）；驱动安装/测试签名/安全策略变化仍走 AUTH_REQUIRED，不降级。
7. **变更控制**：改三平面边界、contracts 协议、OS Adapter 策略、音频签名策略 ⇒ 新 ADR（§14.3）；性能数字只在固定硬件与方法下调整，原始 benchmark 不删除。
8. **禁止编造**：FPS、时延、编译成功、驱动签名、安装与兼容性证明一律以留存证据为准（§14.1）。

## 6. 状态更新规则

- 任务状态取值：`未开始 → 进行中 → 已完成 / BLOCKED / HOLD / NOT_RUN`。可选任务未授权/未触发时记 `NOT_RUN`（ADR-011 D1，须在对应 run 的 decision.md 记录原因与复评触发条件）；Gate 汇总任务可在上游非完成终态下产出 HOLD/STOP 报告（ADR-011 D2）；只有**汇总 Gate 任务与用户确认**能把整个里程碑置为通过。
- 置「已完成」须同时满足：① 11 字段中 DoD 全部达成；② 证据文件已存在并标注 run-id；③ 无越 Gate 改动；④ 自动化测试全绿。
- 真实环境验收未完成时，自动化部分最多记「进行中（CI 已过，真机待验）」，**不得记已完成**。
- 状态修改必须在任务文档「状态」行与本文 §3 注册表同步更新，并在文末变更记录追加一行（不得覆盖历史）。

## 7. 文档相互关系

```
ARCHITECTURE_BASELINE.md（唯一事实来源）
   │  追溯
   ├── docs/tasks/MASTER_TASK_PLAN.md（本文件：注册表 + 状态 + 规则）
   ├── docs/tasks/M0~M6_TASKS.md（任务明细，11 字段/项）
   ├── docs/tasks/TASK_DEPENDENCIES.md（门禁 + BLOCKED_BY + AUTH 登记表）
   ├── docs/tasks/ACCEPTANCE_MATRIX.md（FR/NFR/R/§15 × 任务 × 证据）
   ├── docs/tasks/EVIDENCE_SPEC.md（证据索引与归档规范，ADR-011 D5）
   └── AGENTS.md（Agent 执行规则浓缩）
```

## 8. 变更记录

| 日期 | 版本 | 变更 | 依据 |
|---|---|---|---|
| 2026-11-10 | v1.0 | 初版：50 项任务（M0:7/M1:8/M2:7/M3:9/M4:6/M5:8/M6:5）、G0–G5 门禁体系、验收矩阵、AGENTS.md | 架构基线 v1.0 + 用户任务规划指令 |
| 2026-11-11 | v1.1 | 验收修复（ADR-011）：M2-T6 改可选+NOT_RUN 不阻塞 G2；六个 Gate 任务 AGGREGATE 化（报告必达）；M5-T3/M5-T9 拆分（任务总数 50→51）；G5 双交付等级 GO(LEVEL=L1/L2)；新增 EVIDENCE_SPEC 证据索引归档规范；新增 SYS_CHANGE 系统状态变更确认机制；环境表补齐 VS 工具链/GStreamer 并记录探测误报修正 | ADR-011 + 用户验收指令（架构基线 v1.0 零改动） |
| 2026-11-11 | 状态变更 | M0-T1 未开始 → **已完成**（run G0-20261111-174257-8532）：verify-environment v1.0 + schema + 自测 5/5 + 幂等 YES；environment.json 真机生成（Build 26200.9974）；工具链实测落档；WDK 记录不安装原因；docs/platform-windows.md 快照；一致性检查 38/38 | M0_TASKS DoD 四条 + MASTER §6 规则 + EVIDENCE_SPEC |
| 2026-11-11 | 状态变更 | M0-T2 未开始 → **已完成**（run G0-20261111-182351-1DB8）：官方 Windows-Camera Sample 原样构建（commit 626f8b19，MIT，SBOM 0.2 五新增条目）；3 轮注册→拉流（TestVCam 30 帧校验×3）→Windows Camera 合成画面像素级留证→注销循环全通过，设备实例 ID 逐轮一致；完整回滚（/Uninstall + COM 键删 + 目录删 + Frame Server DLL 缓存处置）终态断言 ABSENT/COM=no；SYS_CHANGE 台账 3 项均经用户确认；偏差（BuildTools 无 VS IDE→MSI 不可构建，README 键 + 官方 Installer 控制台替代）记 run decision.md §3；复现文档 `platforms/windows/virtual-camera/README.md` | M0_TASKS M0-T2 DoD + AGENTS §3 SYS_CHANGE + 基线 §14.1/§14.3（无 ADR 级边界触碰） |
| 2026-11-11 | 状态变更 | M0-T5 未开始 → **已完成**（run G0-20261111-212232-D720）：纯书面研究（无构建/安装/系统变更，task 定义禁止）；①WDK/EWDK 版本矩阵（28000.2526 配 VS 2026 / 26100.6584 配 VS 2022 / EWDK 独立许可）+ SysVAD 构建条件（main 需 v142 工具集 + WIL submodule——本机仅 v143/v145，缺口书面确认）；②签名四路径矩阵（HLK/attestation/preproduction/test；原样 sample 有 HLK 预期失败项 ⇒ 不可直接提交；本机永不测试签名）；③硬边界写入 platform-windows.md §6；④测试机 unconfirmed 保持 ⇒ Track B HOLD + 复评三触发条件；⑤Track A 三候选许可/分发（VB-Cable/VoiceMeeter Donationware+Volume Licensing、VAC 商业 $30/$50+custom version 捆绑通道，**不默认随产品捆绑**）；⑥GO/HOLD 触发条件 + Track A/B 边界声明。产出：run decision.md（官方引用 10 项，访问日期 2026-11-11）+ licensing-sbom.json 0.3（6 条 research-only）+ docs/licensing.md v0.1（新建）| M0_TASKS M0-T5 DoD + AGENTS §6（SBOM）+ 基线 §2.2/§14.1（书面任务，全部未实测判断标「待实测确认」） |
| 2026-11-13 | 状态变更 | M0-T4 未开始 → **已完成**（run G0-20261112-191515-3C36）：Frame Server 真机事实 F1-F11（LocalService S-1-5-19、运行中 Session 0、完全按需启停、SCM 7036 不记录启停、提权模块表确认 VirtualCameraMediaSource.dll 加载、sdshow 交互用户仅查询权限）；最小 IPC 身份 PoC（源码入库 `tests/contract/ipc-identity-poc/`，cl /O2 /W4 exit 0）12 项矩阵 11 pass / 1 partial=T5（LS 可 OS 级连接用户 DACL 授权管道⇒跨会话连通可行；但服务端 OpenProcess→token 跨会话查询失败⇒进程级身份校验不可行→fail-closed 生效）；T7b 实测否定基线 §5.1 共享内存用户侧前提（用户不能建 Global\ section），T7a 反向可行；SC#3 服务重启 0s 恢复 + 30 帧验证；多用户同账户双会话 29/30 帧；SYS_CHANGE 3 项均经用户确认并完整回滚（ABSENT OK count=0、计划任务已删、Temp/Public 清理）；**R-02=GO**：Named Pipe 首选（帧随控制通道，吞吐留 M1-T4/T5 实测）、LS broker Global section 备选（需新 ADR）、管道 DACL=OS 身份边界五条写入 M1-T4/T5 约束，待 M0-T6 后以首个 ADR 正式化（涉及基线 §5.1 调整，基线 §14.3）；perf.json N/A（无性能验收指标，不伪造数据）；K1-K7 未验证项记 run decision.md §7；一致性检查 38/38 | M0_TASKS M0-T4 DoD + AGENTS §2/§3/§4/§8 + 基线 §5.1/§12/§14.2（R-02 为 G0 GO 前置条件） |
| 2026-11-13 | 状态变更 | M0-T6 未开始 → **已完成**（run G0-20261113-153144-57a0）：contracts/ 三子目录占位 README（冻结流程+版本承诺，无协议字段）；tools/collect-evidence v1.0（init/manifest/validate/verify/--selftest，stdlib-only，EVIDENCE_SPEC §2 生成器；字节级幂等；init 拒绝已存在 run；selftest 16/16 + CLI 场景 9/9）；docs/adr/ 机制补齐（README 编号/生命周期/触发条件清单 + TEMPLATE；ADR-011 已在库 ⇒ 编号检查后新 ADR=ADR-012）；**ADR-012**（R-02 正式化 CONDITIONAL_GO：Named Pipe 控制通道 Accepted；帧承载=管道复用首选、是否保留由 M1-T4/T5 实测（P1-3）决定、未实测达标不得标记生产可用；七条安全设计要求 S1-S7——LocalService SID 非专属/最小 DACL/防远程与抢占/双向认证与多用户隔离/PoC 异步取消风险（禁止复制）/吞吐理论与验证条件/共享内存备选启用条件；新实测事实 V7=FrameServer SERVICE_SID_TYPE UNRESTRICTED + per-service SID）；docs/TECH_DEBT.md 新建（P1-1/P1-2/P1-3 正式登记，OPEN，未完成验证不得 CLOSED，责任任务 M1-T4/M1-T5）；M1-T4/T5 字段挂接技术债；基线文件零改动（§5.1 修订记录于 ADR-012 §5，升级留基线评审）；零系统状态变更（SYS_CHANGE=[]）；偏差 3 项记 run decision.md §3 | M0_TASKS M0-T6 DoD + AGENTS §9（ADR 模板与变更控制）+ 基线 §14.3 + 用户 M0-T6 指令（含 P1 闭环要求） |
| 2026-11-13 | 状态变更 | M0-T3 未开始 → **已完成**（run G0-20261113-201619-b4dc，复用 M0-T2 构建产物 SHA-256 一致）：双独立应用消费矩阵完成——**应用 B（Chrome 157.0.8103.51，getUserMedia 测试页 `tests/fixtures/getusermedia/` + 本地控制服务）全路径 PASS**（独立渲染 640x480@30 合成帧、与相机应用经同一 Frame Server 并发（不同设备变体）无干扰、Stop/Start（track 停止 1ms / FS 拆除 ~36s / 重建 225ms / FS 冷启 0.6s）、使用中移除即 track ENDED 0 错误、重注册**不自动恢复需手动重开**（实测确认）、前台化帧数证据 1861@fps123.3）；**应用 A（Windows 相机 2026.2608.1.0）FAIL（稳定消费能力）**——收口逐图审计修正判定语义（§2a）：首次渲染合成帧成功（pos0/2/4 截图），但摄像头切换间歇抛 0xA00F4241<CameraSwitchFailed> 且错误态持久不可自愈（重启/SE 排查/FS 重启均无效），TestVCam 同日通过 ⇒ 应用侧问题，作 R-03/R-12 设计输入（任务字段 9 规定非 M0 失败条件）；真·同设备并发 N/A（A 侧阻断）如实记录；生命周期 A1→B2→A3→B4 四轮循环实例 ID 确定性一致无残留；终态断言设备 ABSENT + COM=no + 目录已删（sc stop frameserver 释放 DLL 缓存）；SYS_CHANGE 10 次 UAC 全部逐项批准（SC-1~SC-6 台账 + 回滚闭环）；偏差 D1-D13 记 run decision.md（含证据命名失准 2 处收口审计发现与修正、遮挡窗口 rVFC 停摆方法学、Chrome 中途自动更新）；证据九文件齐全 + manifest 86 文件 INTEGRITY-OK + 人工审计（4 张含真实场景 media_content=true 30 天保留）；docs/platform-windows.md §8 落档；一致性检查 38/38 | M0_TASKS M0-T3 DoD + AGENTS §3/§4/§8 + 任务字段 9（互斥/失败事实非 M0 失败条件）+ 基线 §10.2/§14.1 |
| 2026-11-13 | 状态变更 | M0-T7 未开始 → **进行中**（run G0-20261113-223247-7bc7）：G0 Gate 汇总审计执行——①六任务六 run 审计链勾稽（8532/1DB8/D720/3C36/57a0/b4dc ↔ 21035c8/22397a0/377e5d5/5353c17/eb7286c/6ee14bd 全部在 git 历史验证）；②collect-evidence verify 全覆盖（工具 RUNID_RE 大写 hex 修复，selftest 16/16；5 run INTEGRITY-OK，b4dc 经前缀哈希纯追加证明 + 用户授权终止遗留轮询器后固化）；③manifest 修复台账 5 run（就地修订保留手写 description，未用工具重建——build_manifest 会重置逐文件元数据）；④逐截图人工复核 11 张（首帧活帧相位/D13 误名勘误/4 张 media_content=true 保留期 2026-12-13）；⑤门审时点终态断言（VCAMDEVAPI=0、CLSID {7B89B92E-…} ABSENT、目录 ABSENT、FrameServer STOPPED）；⑥G0 九项强制条件判定 + 摄像头缺陷四能力分列裁定（KI-G0-1 切换失败/ KI-G0-2 同设备并发 NOT_VERIFIED 登记为独立已知缺陷，G1 责任任务与闭环条件显式化）；⑦状态一致性修复（本表统计 5→6 已完成补 M0-T3；M0_TASKS 概览 M0-T5 状态单元同步）。**GATE=G0 判定建议=GO 候选（待用户确认，AGENTS §9）**；确认后置已完成并解锁/维持 M1 BLOCKED 决策 | 用户 M0-T7 Gate 验收指令 + AGENTS §2/§9 + 基线 §9/§14.2 + ADR-011/012 + EVIDENCE_SPEC |
| 2026-11-13 | 状态变更 | M0-T7 进行中 → **已完成**；**G0=GO 正式生效（用户确认，AGENTS §9），M1 解锁**：①b4dc 遗留轮询器经用户会话内终止（22:47，Git Bash /F 转义修正后执行），log 终态 393,570B 固化，manifest 更新 + verify → **七 run 全部 INTEGRITY-OK（7/7）**；②§14.2 十字段报告交付（STATUS=GO 候选：上游 61 项 59 pass/1 fail/1 partial + 门审 9 项全 PASS；九项强制条件全 PASS；无不可解释证据冲突）；③用户确认后执行：M0-T7 置已完成、状态统计（已完成 7、M1 解锁、M2–M6 保持 BLOCKED）、**M1-T6 字段挂接 KI-G0-1/KI-G0-2 强制闭环项（字段 1+8）**、platform-windows.md §8.3 补 L-1（staging 脚本停止条件教训）、EVIDENCE_INDEX 行更新；④一致性检查 38/38 | 基线 §9/§14.2 + AGENTS §9（用户确认先行）+ run G0-20261113-223247-7bc7 decision.md §9/§10 |
| 2026-11-13 | 状态变更 | M1-T1 未开始 → **已完成**（run G1-20261113-230809-9e2c，M1 首任务）：Rust workspace 三 crate（media-core 零依赖 / gst-adapter / device-bridge，依赖方向单向 gst-adapter·device-bridge→media-core，workspace lints unsafe_code=forbid + clippy unwrap/expect_used=warn）；gstreamer-rs 0.25.4 真实 MSVC 链接验证（pkg-config 0.29.2 用 GStreamer SDK 1.28.3 自带 exe，零安装 SYS_CHANGE=[]；测试真实加载 DLL 版本≥1.24 断言 + videotestsrc 注册表扫描 + gst-launch 管线 exit 0）；本地 CI `scripts/ci.ps1`（fmt-check + clippy -D warnings + test 全绿，clippy 抓出 1 处测试缺陷修复后过——CI 有效性正面证据）；ADR-012 类型守卫测试（TransportPolicy::ADR012_DEFAULT 管道首选无实测背书）；threat-model.md v0.1（六信任边界 B1-B6 + 隐私映射）；SBOM v0.4 滚动机制（4 新条目 + Cargo.lock 59 包闭包权威，全 MIT/MIT OR Apache-2.0）；偏差 D-1：kstring pin 2.0.2（2.0.4+ 需 rustc≥1.96 > 本机 1.95）；**M1-T3 与 ADR-012 顺序冲突仅提修订建议（方案 A 顺序对调 / 方案 B 重定义承载抽象）不擅改任务文档与基线**（约束 6）；P1-1/2/3 与 KI-G0-1/2 OPEN 保持；已知限制：GitHub Actions CI 未接入（字段 5 仅要求本地 CI，如实记录）；manifest 9 文件 INTEGRITY-OK；一致性检查 38/38 | M1_TASKS M1-T1 DoD + AGENTS §6/§7 + 基线 §3.4/§8/§13 + ADR-012 + 用户 M1 启动指令（含约束 1-6 与 push 授权） |
| 2026-11-14 | 状态变更 | M1-T2 未开始 → **已完成**（run G1-20261114-085728-657b）：进程内视频测试管线（`videotestsrc(is-live, smpte 静态彩条)→videoconvert→capsfilter(NV12 1280x720@30 固定)→queue(4条/8MiB/500ms+leaky=downstream)→appsink(2条+drop)`，CREATED/PLAYING/STOPPED/ERROR 四态 + 限时等待全 API）；**caps 决策记录入库 contracts/media/README.md**（NV12 四条理由 + 实测布局 stride=[1280,1280]/offsets=[0,921600]/map=1,382,400）；帧元数据（seq/PTS/duration/格式/平面/stride/offset/接收双时钟源/首段哈希）+ 指标快照 API；测试 29/29 CI GREEN（含新建 tests/integration/ 10 项：T1-T10 逐项映射指令要求）+ **perf.json 实测**（快消费 10s 299 帧@29.978fps 零丢帧零违例积压峰值 1；慢消费 200ms/帧 → 146 overrun 积压封顶 4=上限——内存有界实证；T9 确定性构图哈希跨启动一致）；开发缺陷 4 项测试抓出修复（**PTS 单调性跨周期假报 → 运行内不变量语义**、guint 属性类型、duration min 初值、clippy 三项）；SBOM v0.5（+8 包全 MIT 系，闭包 68 包）；media-core 零改动（管线以 FramePolicy 为输入——解耦实证）；证据级别显式声明：**进程内 GStreamer 测试 = CI 级证据，非 OS 虚拟摄像头验证**（AGENTS §4）；SYS_CHANGE=[]；一致性检查 38/38 | M1_TASKS M1-T2 DoD + AGENTS §3/§4/§5/§6 + 基线 §3.4/§4.4/§11-5 + 用户 M1-T2 指令（测试要求 1-8 / 架构边界 6 条 / push 授权） |
| 2026-11-14 | v1.2 计划修订 | **M1 任务体系修订（方案 B，落实 ADR-012，用户指令 2026-11-14；仅修订任务体系，不执行 M1-T3）**：①**M1-T3 重定义**「共享内存视频 Ring Buffer」→「传输无关 FrameEnvelope、帧缓冲抽象与契约测试」（全 11 字段：版本化 FrameEnvelope 二进制契约——格式/尺寸/PTS/duration/seq/generation/graph_version；NV12/BGRA 布局合法性验证（与 M1-T2 NV12 实测布局一致性锚点：stride=[1280,1280]/offsets=[0,921600]/map=1,382,400）；传输无关有界帧缓冲接口与缓冲策略；契约测试坏魔数/坏长度/溢出/版本不符/seq 重放/旧代际/资源上限 + golden test vectors（Rust↔未来 C++ 消费端共享）；**禁止 Global Section/共享内存 Ring/特权 Broker/产品级 Named Pipe**；原跨进程共享内存测试要求转移 M1-T4/T5 真实双进程任务，Mock 不得假装完成）；②**M1-T4 增补第二交付线**（FrameEnvelope 共同契约 + 真实双进程候选帧传输 + P1-1/P1-2 闭环 + NV12/BGRA×720p30/1080p30 传输侧性能矩阵 + P1-3 性能判定报告；依赖新增 BLOCKED_BY M1-T3；gst-adapter 仅允许最小必要接口扩展）；③**M1-T5**「IPC ring 读帧」→「接入已验证 Device Bridge 帧承载通道」（默认 Named Pipe 候选路径；M1-T4 判定不达标 ⇒ 暂停 MediaSource 数据路径集成 + 新 ADR 定备选，**禁静默回退 Ring**）；④**M1-T6 链路描述修订**（Rust/GStreamer → Device Bridge → Windows MediaSource → 真实消费应用；KI-G0-1/2 强制闭环与全部真机验收标准不变）；⑤同步文档：contracts/ipc（M1-T3 frame-envelope 草案范围 + M1-T4 control-v0.1）、contracts/media（FrameEnvelope 一致性锚点注记）、TASK_DEPENDENCIES（v1.2：M1-T4 新增依赖边 + 关键路径/并行组/mermaid 同步）、ACCEPTANCE_MATRIX（FR-006 G1 格补 M1-T3/T4 标注）。任务总数 51 不变；依赖无环（T1→T3→T4→T5→T6→T7→T8，T2→T6）；历史任务 ID、已完成任务与证据 run 全保留；**架构基线零改动（SHA-256 校验一致）**；G0=GO、G1 未放行、P1-1/2/3 与 KI-G0-1/2 OPEN 不变 | 用户 M1 任务体系修订指令（方案 B，2026-11-14）+ ADR-012（D2/D3-S6/D3-S7/D4）+ M1-T1 run G1-20261113-230809-9e2c decision.md §5 修订建议 + 基线 §14.3（落实已接受 ADR ⇒ 无新架构决策，无新 ADR） |
| 2026-11-14 | 状态变更 | M1-T3 未开始 → **已完成**（run G1-20261114-104836-24c7，启动依据 /goal resume）：①**FrameEnvelope v1 契约**（`runtime/media-core/src/envelope.rs` 新建：96 字节小端固定头——MAGIC `SVFE`/version=1/flags=0/header_size=96/payload_len/seq/generation/pts_ns/duration_ns/format(1=NV12,2=BGRA)/plane_count/width/height/graph_version + 4 槽平面表 stride/offset；encode/decode/validate 全程 u64 checked 算术；13 类 DecodeError 带 KIND 稳定名；几何规则 NV12 双平面 stride≥width/UV offset≥Y 末尾/required=offset1+stride1×⌈h/2⌉、BGRA stride≥w×4、payload_len≥required 允许余量；18 单元测试含 M1-T2 实测锚点）；②**传输无关有界帧缓冲**（`runtime/device-bridge/src/framebuffer.rs` 新建：`FrameBuffer` trait（Send 对象安全）+ `BoundedFrameBuffer`（Mutex<VecDeque>，毒化恢复）；BufferLimits 4帧/32MiB（M1-T2 背压锚点 queue-max=4）双预算；RejectNew/DropOldest 显式策略；DropOldest 逐出至双预算皆满足、单帧超预算恒拒；`BufferLevels.dropped` 丢弃可观测计数（字段 5-4）；代际推进重置序号表、seq≥1 严格递增跳空允许、重放/旧代际显式错误码；read_latest(generation) 旧代际拒绝；10 单元测试 + dyn Send 跨线程）；③**契约测试 crate**（`tests/contract/` 新建 workspace 成员 #5：金样本 `golden/frame_envelope_v1.txt`——4 VALID（NV12/BGRA canonical + payload 余量 + 1920 对齐 stride）+ 13 ERROR（全部错误码路径），由 `golden_gen.py` 纯 Python struct.pack LE **独立推导**（零共享代码，生成器存档 run 内）；手写行格式解析器；VALID 解码+字段断言+重编码逐字节一致、ERROR KIND 匹配、M1-T2 布局锚点经金样本断言、缓冲契约 7 类测试）；④**契约文档**（`contracts/ipc/frame-envelope-v0.1-draft.md`：字段表/几何规则/错误码表/金样本规范/缓冲语义/**防 Mock 冒充边界声明**；C++ 侧 pack 警告）；⑤SBOM v0.6（**+0 第三方 +1 自有 crate**——金样本路线刻意零新依赖；闭包 69 包第三方恒 64 全宽松、无 GPL/未知许可）；CI 全绿 **71/71**（media-core 25 + device-bridge 12 + contract 12 + gst-adapter 12 + integration 10）；开发缺陷 5 项测试/CI 抓出修复（金样本 seq 撞号、占位残句、clippy 无用转换/生命周期/借用、错误 debug_assert、dead_code cfg(test)）；**约束符合性 7 条**（不修改产品代码既有模块/gst-adapter 与 contracts/media 零改动、不越界 M1-T4/T5、SYS_CHANGE=[]、不改 Gate 状态、**零跨进程实现**——workspace 无 Global Section/Ring/Broker/Named Pipe 代码、历史保持）；证据九文件齐 manifest INTEGRITY-OK（perf/device-enumeration/screenshots 为显式 N/A 声明——修订后字段 7 CI 级证据）；G0=GO、G1 未放行、P1-1/2/3 与 KI-G0-1/2 OPEN 不变；一致性检查见 commit | M1_TASKS M1-T3（2026-11-14 修订后定义）DoD + AGENTS §3/§4/§5/§6/§7 + 基线 §4.2/§10.1 + ADR-012（D2/D3-S7）+ 用户 /goal resume 启动指令（方案 B 修订交付后的 NEXT_TASK 契约） |
| 2026-11-14 | 状态变更 | M1-T4 未开始 → **已完成**（run G1-20261114-152216-c04d，commits b1af308..52e1fc5，启动依据用户 /goal M1-T4 任务文档指令）：①**控制通道**（control-v0.1 契约 9 KIND + 8B 记录头限长 fail-closed；服务端 tokio accept 循环 + 三步握手[版本协商/challenge 回显逐字节比对/会话绑定] + 有界 DropOldest 帧队列 + 心跳/超时；客户端独立进程 + S3 服务端映像名核验 + 重连保留锚）；②**P1-1 安全**（DACL 位 18 组合实证矩阵[GW 非最小/最小写授权=GW+GR/GRGW 走私 FILE_CREATE_PIPE_INSTANCE ⇒ ADR-012 GRGW+FIRST 组合获实证支持]、FIRST_PIPE_INSTANCE 抢占防护、REJECT_REMOTE_CLIENTS=0x8、未授权 SID/冒名服务端/impostor 负向测试、fail-closed 模糊 8 项；**NOT_RUN**：per-service SID/LS 跨身份真机 DACL[需提权，复评 M1-T6]、跨用户负向[用户指令延后 M1-T6]）；③**P1-2 CLOSED**（tokio 承担重叠 I/O 零手写 CancelIo + async_safety 六场景 + 50 轮句柄/线程双泄漏断言）；④**P1-3 判定 `PIPE_CARRIER=NO_GO`**（阈值先于测量提交 7775c79；真实双进程 4 组合 × debug/release × 两轮：完整性/吞吐/FPS/场景全过——42.06~252.67 MB/s ≥0.95×理论、FPS 30.25~30.33、S-RECONNECT 旧代 100% 拒绝、S-BACKPRESSURE 有界；**TH-08 p50/p95 于 C2/C3/C4 稳定不达标**[传输受限 ~500MB/s，p99≤1 帧间隔四组合全过]）；⑤**ADR-013（Proposed 待用户确认）**：记录失败事实 + 承载路径二选一[D4 broker 评估 / 阈值重判]，未经确认不实施任何备选；M1-T5 数据路径集成暂停；TECH_DEBT P1-2→CLOSED、P1-1/P1-3 残余显式登记；threat-model B1 协议威胁建模产出；SBOM 无新增依赖（v0.6 维持）；SYS_CHANGE=[]（schtasks 授权未动用——环境非提权，NOT_RUN）；测试 135/135（fmt/clippy -D warnings 全清）；一致性检查 38/38 | M1 任务文档（M1-T4正式开发与验收.md）DoD + M1_TASKS M1-T4（方案 B 修订后）11 字段 + AGENTS §2~§9 + ADR-012 D2/D4 + 基线 §5.3/§10.1/§11 |
| 2026-11-14 | 复评判定入库 | **ADR-013 D3 选项乙复评完成（run G1-20261114-161532-1e1b，用户 /goal 指令授权；M1-T4 状态不变，P1-3 关闭）**：①**阈值链先于测量**（dc36973 PERF_PLAN v1.1 分级目标+TH-08R/08E/13/14+NFR-03 预算分解 → 7dce5ec 六段插桩[端到端 QPC 方法不变] → ba2b70d 段3c 方法修正 v1.1.1 → b0344dc 执行器 → 1b6a5ca 测量中勘误 v1.1.2[TH-14-① 比对基准→投递帧数，先于分析提交]）；②**Release 复测全过 ⇒ `PIPE_CARRIER_R=GO`**：G1 必需规格（C1 720p NV12，TH-08R=原阈值不放松：p50 2.72~2.83/p95 5.23~5.46/p99 5.50~5.81ms）+ 扩展规格 C2/C3/C4（TH-08E 18.75/37.5/33.3ms：实测 p50 6.05~15.58/p95 7.72~18.87/p99 8.64~20.66ms）各 3 短轮 + TH-13 长窗（C1 30min 54000 帧 + C2-C4 各 10min：FPS 30.30、dropped=0、内存比率 ≤1.39、漂移 ≤+7.51%）+ TH-09/10 场景复归 + TH-14 六段勾稽（C4 e2e 15.22ms≈内核搬运 46%+缓冲复制 51%，细化 transfer-bound；~500MB/s=观测值非物理极限）；完整性 TH-01~05 全程零违例（含长窗 C1 74.6GB/C4 149.3GB 校验）；**与 v1.0 结果噪声内复现**——原始 `PIPE_CARRIER=NO_GO`（c04d，v1.0 口径）保留，双审计链并行（perf.json dual_audit_chain）；③**P1-3 → CLOSED**（适用范围明确[全规格双进程管道路径]且对应测试全过，授权指令 §5 关闭条件满足）；P1-1 OPEN 不变（→M1-T6）、P1-2 CLOSED 维持、KI-G0-1/2 OPEN 不变；D4/Global Section/Ring 未实施（授权边界）；④**M1-T5 解锁建议条件（指令 §6 六条）满足，解锁生效待用户确认**——M1-T5 保持未开始，真实 Windows MediaSource 消费端验收要求保留；⑤文档同步：ADR-013 §7 回填、TECH_DEBT P1-3 CLOSED、本表状态行+变更记录、EVIDENCE_INDEX 新 run 行（TASK_DEPENDENCIES 结构无变化——M1-T5 依赖边原已满足，无必要修改）；⑥收尾验证：fmt/clippy -D warnings 清、cargo test 141/141、一致性检查 38/38、manifest 77 文件 INTEGRITY-OK；SYS_CHANGE=[]；NOT_RUN：Debug 矩阵复测（TH-12 口径）显式登记；扩展规格全部通过——无「扩展未通过」类交付限制 | 用户 /goal ADR-013 选项乙指令（2026-11-14）+ M1_T4_PERF_PLAN v1.1.2 §4 + ADR-013 v1.1（选项乙 Accepted） |
| 2026-11-24 | 状态变更（待用户确认） | M1-T6 未开始 → **HOLD（待用户确认）**（run G1-20261116-155907-4428）：端到端 720p30 NV12 真机贯通、故障注入/恢复、源码可重建性 PASS；KI-G0-1 证据齐备（建议按条件 B 关闭，须用户确认）；**KI-G0-2 HOLD**（真实相机应用 + Chrome 上午双向失败；晚间定位出 OS 层两条并发通道：WinRT 捕获引擎 / MF Source Reader+DirectShow，同通道互斥、跨通道共存，Chrome ↔ WinRT 双向并发已实测——真实相机应用待干净状态复测）；安装生命周期 NOT_RUN（UAC 未获同意）；用户切换 NOT_VERIFIED（单账户）。本轮修复并真机验证：trace 门崩溃（3bc03f0）、陈旧门、占位帧回调预算（此前 15–33ms/帧）、生产者多会话扇出、管道 DACL 配方（ADR-012 S2 不可部署 → ADR-014 Proposed）。新登记技术债 P1-4（FIXED）/P1-5/P2-2/P2-3/P2-4/P2-5。按 goal「未满足任一强制验收条件不得标记完成」，M1-T7/M1-T8 未启动、G1 Gate 状态未改 |
| 2026-11-24/25 | 状态变更（仍 HOLD，待用户确认） | M1-T6 晚间进展（run G1-20261116-155907-4428，用户在场）：①**安装生命周期 PASS**（3 个完整的注册→使用→注销周期，17:47–17:59，逐轮残留检查干净；Chrome 轨道在设备注销时触发 `ended`；Frame Server 侧 trace 关闭后零写入经 9 次提权读数证实）；②**KI-G0-2 用真实相机应用定论 HOLD**：全新启动的 Windows 相机应用与 Chrome 双向互斥（二者同属一条并发通道，WinRT 捕获引擎类客户端可并发），goal 指定配对无法并发，冲突在 Shutu 之上；③**ADR-014 Accepted**（用户接受，D4 追加），P1-4 CLOSED；④两项根因（P2-2 读循环 156.25ms 轮询周期、P2-4 生产者进程 DACL 取决于启动方式）已定位并按用户批准修复（commit 8c9f345 / 78e0e45；测试 Rust 158/158、C++ 466/466；干净克隆可重建性 PASS），新 DLL 的部署与真机复测因 2026-11-25 08:36 的 UAC 未获响应而未执行；⑤M1-T7/T8 未启动、G1 Gate 状态未改 |
| 2026-11-25/26 | 状态变更（仍 HOLD） | M1-T6 两项修复部署与真机复测完成（run G1-20261116-155907-4428）：新 DLL 05c5f040 于 11-25 14:4x 部署（用户在场点 UAC）；11-26 受控复测（标记先行于 Frame Server 启动在位，svchost 38320）证实——P2-2：DLL 收帧标记间隔 30/31/3239/3326/3340/3324 ms（稳态 100 帧均值 3330.0ms ⇒ 30.03fps 匀速，**156.25ms 批次消失**）、首帧 open 后 0.30s；P2-4：`open: OK verified pid=20744`（映像核验在 Frame Server 内生效，denied=0、corrupt=0）；另有 11-25 14:55 会话（svchost 15912）`open: OK verified pid=36924`（delivered=844）。**P2-2 / P2-4 → CLOSED**（commit 6a6a150）；NFR-03 完整交接时延 p95 全量复测归 M1-T8；P2-6 登记并补充取证（commit 12370e0 / 6c52b7b，下溢出现于部署/重启边界会话启动阶段）。M1-T6 维持 HOLD（KI-G0-2 未闭环） |
| 2026-11-28 | 状态变更（仍 HOLD；用户确认） | **M1-T6-R2 整改轮 T1（状态与证据同步）**：①用户确认 M1-T6 维持 HOLD，批准 KI-G0-1 按条件 B 关闭（M0-T7 闭环条件①分支 B：缺陷复现并定位分域——0xA00F4241 两类根因归类：(a) 11-23 Frame Server 崩溃=trace 门 Shutu 缺陷 commit 3bc03f0 已修复；(b) 消费者占用类=P1-5 追踪）；②P1-5 中阻塞 G1 的验收与修复责任重新归属 M1-T6-R2（TECH_DEBT 责任任务同步）；③过期措辞清理：M1_TASKS 总览行/字段 11（安装生命周期已 PASS、两项修复已复测）、TECH_DEBT P2-2/P2-4 残留待办、DIFF_NOTES、EVIDENCE_INDEX 行（历史变更记录不覆盖）；④T1 证据核查：P2-2 的采样间隔/标记间帧数/单位/换算对原始 trace 验算吻合（svchost 15912 会话稳态 100 帧标记均值 3332.4ms ⇒ 30.01fps；svchost 38320 会话 3330.0ms ⇒ 30.03fps——与记录一致）；**KI-G0-1 证据主档更正**：run decision.md §3 原引 producer-chain-480*.json 为 11-23 崩溃窗口期空失败文件（0 字节，stderr=等待会话超时），真实证据=trace-day2-1532 svchost PID 41352 会话（18:11:38→18:16:32：`StopInternal delivered=5047 recon=22 corrupt=0`、`budget_viol=0`），已在 run decision.md 追加补注并同步 manifest/SHA256SUMS；⑤TASK_DEPENDENCIES / ACCEPTANCE_MATRIX 核查无需修改（无依赖边与单元格变化）；⑥ADR-014 追加 §7 后续验证记录（U3/D4 真机证据 2026-11-25/26 取得，v1.1 补充）；⑦M1-T7/T8 未启动、G1 Gate 状态未改 | M1-T6-R2 任务书（用户 2026-11-28）+ AGENTS §7/§9 + M0-T7 run decision.md §5 KI-G0-1 闭环条件 + EVIDENCE_SPEC + ADR README 生命周期 |
| 2026-11-28 | 状态变更（仍 HOLD） | **M1-T6-R2 整改轮 T2/T4（OBS 兼容矩阵 + trace 诊断，run `G1-20261128-112614-5762`）**：①SYS_CHANGE 5 项均经用户批准（winget 安装 OBS Studio 33.0.3 / trace 标记写入 / frameserver 重启 / LS Temp 捞取 / 标记删除）；②T2 矩阵：单消费（A 相机、B OBS 4269 帧 720p30 首尾帧 SMPTE）与持流连续性（E/F′）全 PASS，**真双应用并发两顺序 5 次尝试全 FAIL**——C/C2（相机先→OBS 后）：OBS 收 5549 帧 30fps 纯黑流（复现 2 次），D（OBS 先→相机后）：相机应用无法切换到该虚拟摄像头（与 11-24 相机+Chrome 互斥同类）；③T4 trace 判别（假设：第二源实例是否到达 Shutu DLL）：今日仅 1 次 StartInternal（相机会话 delivered=10628 recon=0 corrupt=0）/0 个第二管道会话——第二源实例从未到达 Shutu DLL，OS DShow 兼容桥对被拒后到者发黑帧流（Chrome 同拒绝呈现为 Device in use）⇒ **失败域=Frame Server 附着层/OS 共享仲裁**（Shutu 生产者/IPC/DLL 之上），本轮 Shutu 侧零代码修改；④**ADR-015 Proposed**（A 继续整改 / B 调整呈现方式 / C 重估并发必要性与交付等级）三案待用户选择；⑤M1-T6 维持 HOLD，NEXT_ACTION=AWAIT_USER_DECISION；M1-T7/T8 未启动、G1 Gate 状态未改 | M1-T6-R2 任务书 T2/T4/T5 + AGENTS §3/§4/§5 + run G1-20261128-112614-5762 test-results.json/decision.md |
| 2026-11-28 | 决策与计划修订（待批准项见注） | **ADR-015 选项 C 落地（用户指令）**：①ADR-015 → **Accepted（选项 C）**：`CAMERA_CONCURRENCY_PROFILE=SINGLE_EXTERNAL_CONSUMER`——至少两种真实第三方应用分别正常消费；不承诺任意两外部应用同时打开同一设备；A/B 未选用留档；**禁止表述为 KI-G0-2 已解决**；②基线修订提案 `ARCHITECTURE_BASELINE-v1.1-REVISION-PROPOSAL.md` 生成（**待用户批准**；批准前 v1.0 生效、主文件零改动、SHA-256 `cc30728f…` 存证保留）——含 G1 修订验收九条、差异清单 D1–D5、内外消费者分发边界原则（内部消费者从 Runtime 获取媒体，不得经自身虚拟摄像头取媒体）、生效日期与适用范围；③TECH_DEBT P1-5 门禁属性 → 首版非阻塞已知兼容性限制（P1 不降、OPEN 保持）+ 复评触发条件登记；P2-5/P2-6 加「影响 G1 测量有效性须先处理、不得豁免」注记；P1-1/P2-1/P2-3 保持 OPEN；④历史证据保护：M1-T6=HOLD 与 M1-T6-R2=HOLD 判定、全部失败记录原样保留；⑤M1_TASKS/MASTER_TASK_PLAN/TASK_DEPENDENCIES/ACCEPTANCE_MATRIX 同步注记；AGENTS.md 评估后零改动（仅引用门禁模板）；⑥M1-T7 解锁前置 = 口径经用户正式确认（批准基线修订）+ M1-T6 修订口径复核完成；M1-T8 独立 G1 验收；M2 仍须 G1=GO——**不得提前放行** | 用户 ADR-015 方案 C 任务书（2026-11-28）+ 基线 §14.3 + ADR-015（Accepted 选项 C）+ AGENTS §8/§9 |
| 2026-11-28 | 基线生效（用户批准） | **基线 v1.1 正式生效（ADR-015 选项 C 落地，第二任务书 P1）**：①`ARCHITECTURE_BASELINE.md` v1.0 → **v1.1**——头部版本行、§9 Gate G1 修订验收口径七条（含任务书 T1.1 补充：AI 零依赖显式化、真帧=内容正确性+时间连续性、M1-T6 基础验收与 M1-T8 长窗验收分工、M1-T8 保留 ≥3 kill 演练与慢/关消费者长窗有界、不豁免用户切换/安全/隐私/权限/装卸）、§5.1-7 SINGLE_EXTERNAL_CONSUMER 注记、§3.5 媒体消费者两类划分与分发边界原则、§12 R-03/R-12 注记、文末修订记录（v1.0 SHA-256 `cc30728f…` @ commit 41fb4b3 存证）；②一致性检查 SHA pin 更新（38/38 PASS）；③各文档「待批准」注记 →「已生效」（M1_TASKS/TASK_DEPENDENCIES/ACCEPTANCE_MATRIX/TECH_DEBT）；④提案文件标注已批准落地；ADR-015 §5 过期 Proposed 表述修正；⑤M1-T7 解锁前置 = M1-T6 修订口径复核完成并经用户确认；依赖图零变化 | 用户基线批准（基线 v1.1 生效与 M1-T7 任务书 §0/T1）+ 基线 §14.3 + ADR-015（Accepted 选项 C） |
| 2026-11-28 | 状态变更（待用户确认完成） | **M1-T6 修订口径完成复核（第二任务书 P2；复用 run 4428 + 5762 证据，零重跑）**：12 项清单——SOURCE_REPRODUCIBILITY / GST_TO_CAMERA / 单应用真帧（相机 5047 帧+探针、Chrome trace+像素、OBS 4269 帧 720p30 首尾帧 SMPTE）/ 分时打开关闭恢复（5762 E/F′ + 4428 生命周期三轮交替）/ KI-G0-1 CLOSED / KILL_RECOVERY（>10 轮）/ FORMAT_NEGOTIATION（3 几何 + 失配安全拒绝）/ INSTALL_UNINSTALL（3 轮残留干净）/ CALLBACK_BUDGET（占位 0 违例、真帧 2/305,347 边际，P2-5/P2-6 挂 G1 测量有效性前置）/ SECURITY（U1/DACL/抢占/冒名/握手 fail-closed 全过，P2-4 CLOSED；P1-1 残余 OPEN）/ 残留检查（保留项用户决定留档，测试残留零）——全部 PASS 或带在册残余 PASS。**裁定**：M1_T6_ORIGINAL=HOLD；**M1_T6_REVISED=PASS_CANDIDATE**；KI_G0_2=OPEN_NON_BLOCKING；BASELINE=v1.1；G1=NOT_RELEASED。**显式未决条件（不得擅自豁免，随完成申请交用户裁定）**：①USER_SWITCH=NOT_VERIFIED（原始属性=M1-T6 字段5步骤4；环境限制=单一可交互账户；部分机制覆盖=M0-T4 T9 同账户双会话 29/30 帧；不可本环境验证、不改写 PASS）；②P1-1 跨用户/非 FS LocalService 负向 NOT_VERIFIED（P1-1 OPEN 保持，G5 复评触发不变）；③ROLLBACK=NOT_DONE 为用户 2026-11-24 既有保留决定（非未验证项）。完成申请已提交，**经用户确认后 M1-T6 置完成并解锁 M1-T7** | 用户基线 v1.1 生效与 M1-T7 任务书 P2 + run 4428/5762 证据链 |
| 2026-11-28 | 状态变更 | **M1-T6 HOLD → 已完成（修订口径，用户确认）；M1-T7 未开始 → 进行中（解锁）**：用户确认完成申请（12 项修订口径清单 PASS 或带在册残余 PASS；显式未决条件 USER_SWITCH=NOT_VERIFIED 环境受限 + P1-1 残余 OPEN 随申请确认接受）；历史 HOLD 判定保留在案不删改；KI-G0-2 = 非阻塞已知兼容性限制（OPEN 保持）；M1-T8 仍为独立 G1 长窗验收（未开始）；M2 仍 BLOCKED 待 G1=GO | 用户确认（AskUserQuestion「确认完成（推荐）」2026-11-28）+ 第二任务书 P2 + 基线 v1.1 |
| 2026-11-28 | 状态变更 | **M1-T7 未开始 → 已完成（run `G1-20261128-181357-2bdc`；基线 v1.1 口径；代码 commit 7ba0474）**：①物理输入路径全链路贯通（HP 5MP → mfvideosrc → FrameEnvelope → Named Pipe → MediaSource → Windows Camera 真实画面）；②九项演练全 PASS——发现（mfdeviceprovider + vcamdevapi 排除真机验证=防自采集递归）、采集（720p30 NV12）、贯通（运动差分 583/1039 像素变化 vs 静止 3/1039 = 基线 v1.1 真帧双判定落地）、切换（gen 2→5，7–541ms，测试卡↔物理双向）、运行时撤销（revoke→立即测试卡）、OS 层撤销（隐私总开关→静默停帧→看门狗 v2 降级→恢复）、递归防护、回归（合成路径 168 测试全绿）；③**新登记 P2-7**（生产者优雅退出 quit/shutdown 路径真机挂起——M1-T6 潜伏缺陷暴露，不阻塞 M1-T7）；④看门狗 v2（Error+停帧双检测）——OS 权限撤销=静默停帧的故障模式发现与修复（v1 仅盯 Error 结构性失明：VideoPipeline 无持久 bus watch）；⑤SYS_CHANGE 1 项（隐私总开关一轮关→开，已恢复）；⑥M1-T8 未启动、G1 未放行、M2 BLOCKED | 第三任务书 P3/P4/P5 + M1_TASKS M1-T7 字段 + run 2bdc decision.md/test-results.json |
