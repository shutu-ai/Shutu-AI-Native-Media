# control-v0.1 草案 —— Named Pipe 控制与帧承载传输契约

> **状态**：草案 v0.1（M1-T4，2026-11-14）。随实现冻结于 run `G1-…M1-T4…`（见
> `docs/evidence/EVIDENCE_INDEX.md` 行）；参考 Rust 实现
> `runtime/device-bridge/src/control.rs`（契约测试 `tests/contract`）。
> **性质**：传输层封装契约——定义「Named Pipe 字节流上一条消息如何分帧、
> 控制消息如何编码、帧消息如何承载 FrameEnvelope、双方如何 fail-closed」。
> **冻结点**：M2-T1 与 Session/Track/Clock 契约一并冻结（届时升 v0.1 → v1.0；
> 冻结前修改走本文档版本递增；冻结后走 ADR）。

## 0. 与 FrameEnvelope v1 的关系（无冻结契约修改）

本契约是 **新增的外层传输封装**，不修改 FrameEnvelope v1 的任何字段
（96 字节头逐字节透传于 FRAME 记录体内；`tests/contract/golden/frame_envelope_v1.txt`
金样本继续全量有效）。`contracts/ipc/README.md` 规划范围（M0-T6）与本契约一致。

## 1. 传输与分帧（8 字节记录头，显式小端 LE）

管道为 **字节模式**（`PIPE_TYPE_BYTE`）。字节流被切成 **记录（record）**：

| 偏移 | 大小 | 字段 | v0.1 约束 |
|---|---|---|---|
| 0 | 4 | BODY_LEN | `u32 LE`；`≥ 1` 且 ≤ 该 kind 的最大允许值（§3） |
| 4 | 2 | KIND | `u16 LE`（§2 消息表；未知 kind 即拒） |
| 6 | 2 | HEADER_VERSION | `u16 LE`；恒 1，非零即拒 |

- 读取方 **先读 8 字节头，再按 `BODY_LEN` 读满记录体**；体不齐 = 对端违约，断连。
- 记录之间无对齐、无填充；全程小端。

## 2. 消息表（KIND 注册表）

| KIND | 名称 | 方向（v0.1 约定） | 体长（字节） |
|---|---|---|---|
| 0x0001 | FRAME | 服务端→客户端 | 96 + payload（payload ≤ 32 MiB） |
| 0x0101 | HELLO | 客户端→服务端 | 32 |
| 0x0102 | HELLO_ACK | 服务端→客户端 | 48 |
| 0x0103 | HANDSHAKE_CONFIRM | 客户端→服务端 | 48 |
| 0x0104 | HEARTBEAT | 双向 | 16 |
| 0x0105 | FORMAT_ANNOUNCE | 服务端→客户端 | 32 |
| 0x0106 | HEALTH | 服务端→客户端 | 32 |
| 0x0107 | SHUTDOWN | 双向 | 8 |
| 0x0108 | ERROR | 双向 | 16 |

### 2.1 HELLO（32B）——客户端身份与会话绑定

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | proto_ver `u16` | 必须等于 `PROTOCOL_VERSION`（=1），不符 → ERROR(BAD_VERSION)+断连 |
| 2 | reserved `u16` | 恒 0 |
| 4 | client_pid `u32` | 必须 > 0（真实进程 PID） |
| 8 | session_id `u64` | 必须 > 0；服务端可配置期望值，不符 → ERROR(SESSION_MISMATCH) |
| 16 | client_nonce `u64` | 任意（ HELLO_ACK 回显锚点） |
| 24 | track_id `u32` | 必须 > 0（v0.1 恒 1） |
| 28 | flags `u32` | 恒 0 |

### 2.2 HELLO_ACK（48B）——服务端接受 + challenge 下发

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | proto_ver `u16` | =1 |
| 2 | reserved `u16` | 恒 0 |
| 4 | server_pid `u32` | 必须 > 0（客户端据此校验服务端进程，S3） |
| 8 | server_nonce `u64` | 任意 |
| 16 | challenge `[u8;32]` | 服务端 CSPRNG 随机，**每连接唯一** |

### 2.3 HANDSHAKE_CONFIRM（48B）——挑战确认

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | client_nonce `u64` | 必须等于 HELLO 的 client_nonce |
| 8 | challenge_echo `[u8;32]` | 必须逐字节等于本连接 HELLO_ACK 的 challenge |
| 40 | flags `u32` | 恒 0 |
| 44 | reserved `u32` | 恒 0 |

### 2.4 HEARTBEAT（16B）

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | counter `u64` | 每连接单调递增，回退即违约 |
| 8 | flags `u32` | 恒 0 |
| 12 | reserved `u32` | 恒 0 |

### 2.5 FORMAT_ANNOUNCE（32B）——帧流描述（建议值）

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | pixel_format `u16` | FrameEnvelope 格式代码（1=NV12 / 2=BGRA） |
| 2 | width `u16` | > 0 |
| 4 | height `u16` | > 0 |
| 6 | reserved `u16` | 恒 0 |
| 8 | fps_milli `u32` | > 0（帧率×1000，30fps=30000） |
| 12 | graph_version `u64` | 与后续帧一致 |
| 20 | max_frame_bytes `u32` | > 0（接收端缓冲建议上限，建议值不强制） |
| 24 | reserved2 `u32` | 恒 0 |
| 28 | reserved3 `u32` | 恒 0 |

### 2.6 HEALTH（32B）——服务在线/离线、格式、健康状态控制面

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | state `u16` | 0=INIT 1=SERVING 2=DEGRADED 3=SHUTTING_DOWN（其余即拒） |
| 2 | reserved `u16` | 恒 0 |
| 4 | backlog_frames `u32` | 发送队列当前帧数 |
| 8 | dropped_total `u64` | 累计丢帧（DropOldest 逐出） |
| 16 | delivered_total `u64` | 累计送达帧 |
| 24 | uptime_ms `u64` | 服务端进程存活时长 |

### 2.7 SHUTDOWN（8B）

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | reason `u32` | 0x01=NORMAL 0x02=INTERNAL_ERROR 0x03=SESSION_TEARDOWN 0x04=RESTART（其余即拒） |
| 4 | reserved `u32` | 恒 0 |

### 2.8 ERROR（16B）——错误码表（稳定名见 §4）

| 偏移 | 字段 | 约束 |
|---|---|---|
| 0 | error_code `u32` | §4 注册表值 |
| 4 | reserved `u32` | 恒 0 |
| 8 | context_seq `u64` | 最后处理的帧 seq（无关时为 0） |

### 2.9 FRAME（96 + payload）

体 = FrameEnvelope v1 的 96 字节头（`media_core::envelope` 编码，逐字节透传）
+ payload。**绑定规则**：`BODY_LEN - 96` 必须 **恰好等于** 头内 `PAYLOAD_LEN`
（记录分帧下不允许头部声明与实际不一致；几何校验按 FrameEnvelope v1 §2 执行）。
接收方必须完成：8B 记录头 → 96B envelope 解码+几何校验 → **完整 payload 接收**
（禁止只验证头部）。

## 3. 长度与数量限制（fail-closed 上限）

| 常量 | 值 | 说明 |
|---|---|---|
| PROTOCOL_VERSION | 1 | 版本协商唯一受支持值 |
| MAX_CONTROL_BODY | 4096 | 控制消息体上限 |
| MAX_FRAME_PAYLOAD | 33_554_432（32 MiB） | 单帧 payload 上限（= FrameBuffer max_bytes 默认预算） |
| MAX_FRAME_BODY | 96 + 32 MiB | FRAME 记录体上限 |
| DEFAULT_HEARTBEAT_INTERVAL | 5 s | 双向空闲心跳周期 |
| DEFAULT_IDLE_TIMEOUT | 15 s | 任何消息的空闲上限；超时断连 |
| DEFAULT_HANDSHAKE_TIMEOUT | 10 s | HELLO→HELLO_ACK→CONFIRM 全程上限 |
| DEFAULT_CONTROL_RATE | 32 msg/s，burst 64 | 握手后控制消息令牌桶；超限 ERROR(RATE_LIMIT)+断连 |

握手 **之前**（本连接第一条记录）只允许 HELLO；其余一律 ERROR(NOT_HANDSHAKED)+断连。
任何未知名、非零保留字段、越界枚举值、长度越限、版本不符、序号回退/重复
（同 generation 内 seq ≤ 已见最大值）、断线重连后旧 generation 帧（§5）
**全部 fail-closed：ERROR + 断连**，不存在「警告后继续」路径。

## 4. 错误码表（稳定 KIND 名；golden 断言与跨语言对照锚点）

| KIND | 值 | 触发条件 |
|---|---|---|
| `BadVersion` | 0x0001_0001 | 记录头版本或 HELLO proto_ver ≠ 1 |
| `BadLength` | 0x0001_0002 | BODY_LEN 越限；控制消息体长不符；FRAME payload 绑定不符 |
| `BadKind` | 0x0001_0003 | 未知 KIND |
| `NotHandshaked` | 0x0001_0004 | 握手前收到非 HELLO / 握手序列错序 |
| `RateLimited` | 0x0001_0005 | 控制消息超速 |
| `SeqReplay` | 0x0001_0006 | 同 generation 内 seq 回退/重复 |
| `StaleGeneration` | 0x0001_0007 | 重连后 generation 未推进（≤ 已见最大值） |
| `PayloadInvalid` | 0x0001_0008 | envelope 解码/几何校验失败 |
| `FormatMismatch` | 0x0001_0009 | 帧与 FORMAT_ANNOUNCE 声明不一致 |
| `SessionMismatch` | 0x0001_000A | session_id 与服务端配置不符 |
| `ChallengeMismatch` | 0x0001_000B | CONFIRM 的 challenge_echo / client_nonce 不符 |
| `IdentityMismatch` | 0x0001_000C | 服务端→客户端校验失败：服务端 PID/映像不符（S3 冒名防护） |
| `Internal` | 0x0001_00FF | 兜底 |

## 5. 时钟、序号与重连语义（M1-T4 设计决策记录）

1. **Session/Track 绑定**：连接身份 = 握手三元组 `(client_pid, session_id,
   track_id)`，在 HELLO→CONFIRM 完成时绑定到连接；此后连接上的一切消息
   隐含属于该三元组，session 不符即 ERROR(SESSION_MISMATCH)+断连。
   连接不携带第二套身份（无 token/票据重放）。
2. **PTS 时钟基准**：`PTS_NS` 语义由上游承载（FrameEnvelope v1 原文），本传输层
   **不解释、不改写** PTS。跨进程时间测量方法：同机进程共享 QPC（Windows 单一
   系统计数器）；生产/接收两侧各取 `Instant`（QPC-backed），传输时延 =
   `recv_instant - send_instant`，按 `(generation, seq)` 关联。P1-3 矩阵即用此法。
3. **重连 generation/seq 语义（重放保护）**：服务端为每条**曾握手成功**的连接
   记录 `(last_generation, last_seq)`。新连接的帧必须满足
   `generation > last_generation`，或 `generation == last_generation 且
   seq > last_seq`（源未重建的续传）；否则 ERROR(SEQ_REPLAY 或
   STALE_GENERATION)+断连。源重建必须递增 generation 并重置 seq（FrameEnvelope
   v1 语义），从根上排除跨连接重放。
4. **消息类型/长度/最大值**：见 §2/§3 表——每消息定长或明确上限，接收方在
   分配前已知精确长度，禁止未验证的大块内存分配。

## 6. 安全声明（ADR-012 D3-S1~S4 的握手层落点；P1-1 ④⑦）

- **信任边界**：本机跨会话的**身份认证由 OS 承担**——服务端管道 DACL
  （最小授权，目标 = `NT SERVICE\FrameServer` per-service SID；U1 实测前
  回退 `S-1-5-19`）+ 客户端侧服务端进程校验（`GetNamedPipeServerProcessId`
  + 映像路径比对，防冒名服务端）。
- **challenge 的作用与保证边界**：challenge/confirm **不提供加密认证**
  （本机无共享秘密前提下不可能），任何本地授权进程理论上可原样回显。
  它提供的是：①连接实例绑定（每连接唯一随机值，陈旧 CONFIRM 必然失配）；
  ②握手顺序强制（错序/缺步 fail-closed）；③活性往返证明。**不得**将其
  表述为身份凭据；冒名防护的实际机制是 §6 第 1 条的 PID+映像校验与 DACL。
- **fail-closed**：任何协议违规 → ERROR+断连；服务端不因单个客户端崩溃
  （accept 循环隔离，客户端缺陷不影响服务端生命周期）。

## 7. 金样本（Golden Vectors）

- 文件：`tests/contract/golden/control_v01.txt`；独立推导器（纯 Python
  `struct.pack`，与 Rust 实现零共享代码）：`tests/contract/golden/control_golden_gen.py`。
- 行格式沿用 frame_envelope_v1 约定：`VALID <name>` / `ERROR <name> <KIND>` 开头、
  `HEX <hex>` 行（每行 64 字节）拼接完整记录字节、`FIELDS k=v,...` 声明期望、
  `END` 结束；`#` 注释忽略。
- 覆盖：8 类控制消息 canonical + FRAME 微帧 + 错误路径
  （版本/长度/kind/保留字段/枚举越界/payload 绑定）。

## 8. 边界声明（防 Mock 冒充）

本契约的**进程内**编解码测试不构成跨进程验证。真实双进程传输与性能矩阵
归 M1-T4 P1-3 实测（`tests/security` + perf harness）；MediaSource（C++）
消费端接入归 M1-T5，其实现前必须先通过 §7 金样本。
