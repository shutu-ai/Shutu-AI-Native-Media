//! control-v0.1 传输契约编解码（M1-T4）。
//!
//! 规范：`contracts/ipc/control-v0.1.md`。金样本：
//! `tests/contract/golden/control_v01.txt`（独立 Python 推导，本实现零共享代码）。
//!
//! 边界：本模块只做字节 ↔ 结构的编解码与 fail-closed 校验（进程内语义）；
//! 连接状态机、握手顺序、限速与重连语义归 [`crate::server`] / [`crate::client`]。
//! 本模块**纯安全代码**（无 unsafe、无分配依赖输入长度的路径——上限先验）。

use media_core::envelope::{EnvelopePixelFormat, FrameEnvelope, HEADER_SIZE_V1};

/// 协议版本（唯一受支持值；不符 → [`ControlError::BadVersion`]）。
pub const PROTOCOL_VERSION: u16 = 1;

/// 消息 KIND 注册表（契约 §2）。
pub mod kind {
    /// 帧记录：体 = FrameEnvelope 96B 头 + payload。
    pub const FRAME: u16 = 0x0001;
    /// 客户端身份与会话绑定。
    pub const HELLO: u16 = 0x0101;
    /// 服务端接受 + challenge 下发。
    pub const HELLO_ACK: u16 = 0x0102;
    /// 挑战确认。
    pub const HANDSHAKE_CONFIRM: u16 = 0x0103;
    /// 双向活性心跳。
    pub const HEARTBEAT: u16 = 0x0104;
    /// 帧流描述（建议值）。
    pub const FORMAT_ANNOUNCE: u16 = 0x0105;
    /// 服务健康状态。
    pub const HEALTH: u16 = 0x0106;
    /// 关闭通知。
    pub const SHUTDOWN: u16 = 0x0107;
    /// 错误通告（发出后断连）。
    pub const ERROR: u16 = 0x0108;
}

/// 长度/数量限制（契约 §3；全部为 fail-closed 上限）。
pub mod limit {
    use super::HEADER_SIZE_V1;

    /// 控制消息体上限。
    pub const MAX_CONTROL_BODY: u32 = 4096;
    /// 单帧 payload 上限（= FrameBuffer 默认 32 MiB 预算）。
    pub const MAX_FRAME_PAYLOAD: u32 = 33_554_432;
    /// FRAME 记录体上限。
    pub const MAX_FRAME_BODY: u64 = HEADER_SIZE_V1 as u64 + MAX_FRAME_PAYLOAD as u64;
    /// 记录头长度。
    pub const RECORD_HEADER_LEN: usize = 8;
    /// 各 kind 的记录体上限。
    pub fn body_cap(kind: u16) -> Option<u64> {
        use super::kind::*;
        match kind {
            FRAME => Some(MAX_FRAME_BODY),
            HELLO | HELLO_ACK | HANDSHAKE_CONFIRM | HEARTBEAT | FORMAT_ANNOUNCE | HEALTH
            | SHUTDOWN | ERROR => Some(u64::from(MAX_CONTROL_BODY)),
            _ => None,
        }
    }
}

/// 线上错误码注册表（契约 §4；稳定名即跨语言对照锚点）。
pub mod err_code {
    pub const BAD_VERSION: u32 = 0x0001_0001;
    pub const BAD_LENGTH: u32 = 0x0001_0002;
    pub const BAD_KIND: u32 = 0x0001_0003;
    pub const NOT_HANDSHAKED: u32 = 0x0001_0004;
    pub const RATE_LIMITED: u32 = 0x0001_0005;
    pub const SEQ_REPLAY: u32 = 0x0001_0006;
    pub const STALE_GENERATION: u32 = 0x0001_0007;
    pub const PAYLOAD_INVALID: u32 = 0x0001_0008;
    pub const FORMAT_MISMATCH: u32 = 0x0001_0009;
    pub const SESSION_MISMATCH: u32 = 0x0001_000A;
    pub const CHALLENGE_MISMATCH: u32 = 0x0001_000B;
    pub const IDENTITY_MISMATCH: u32 = 0x0001_000C;
    pub const INTERNAL: u32 = 0x0001_00FF;

    /// 稳定名（未知码返回 `None`——ERROR 消息解码据此拒绝）。
    #[must_use]
    pub fn name(code: u32) -> Option<&'static str> {
        match code {
            BAD_VERSION => Some("BadVersion"),
            BAD_LENGTH => Some("BadLength"),
            BAD_KIND => Some("BadKind"),
            NOT_HANDSHAKED => Some("NotHandshaked"),
            RATE_LIMITED => Some("RateLimited"),
            SEQ_REPLAY => Some("SeqReplay"),
            STALE_GENERATION => Some("StaleGeneration"),
            PAYLOAD_INVALID => Some("PayloadInvalid"),
            FORMAT_MISMATCH => Some("FormatMismatch"),
            SESSION_MISMATCH => Some("SessionMismatch"),
            CHALLENGE_MISMATCH => Some("ChallengeMismatch"),
            IDENTITY_MISMATCH => Some("IdentityMismatch"),
            INTERNAL => Some("Internal"),
            _ => None,
        }
    }
}

/// 解码/编码错误（KIND 稳定名见 [`ControlError::kind`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// 输入不足（记录头 < 8B；控制消息体短于定长要求）。
    Truncated {
        /// 需要的字节数。
        needed: usize,
        /// 实际字节数。
        got: usize,
    },
    /// 记录头版本或 HELLO proto_ver 不受支持。
    BadVersion {
        /// 实际版本。
        found: u16,
    },
    /// 长度越限（body 声明超上限 / 超出定长 / FRAME payload 绑定不符）。
    BadLength {
        /// 实际长度。
        got: u64,
        /// 允许上限。
        max: u64,
    },
    /// 未知 KIND。
    BadKind {
        /// 实际 kind 值。
        found: u16,
    },
    /// 保留字段非零（v0.1 严格布局）。
    ReservedNotZero,
    /// 字段值越界（零值 PID/session/track、未知枚举、未知错误码等）。
    FieldInvalid {
        /// 字段稳定名。
        field: &'static str,
        /// 实际值。
        got: u64,
    },
    /// FRAME 体中的 FrameEnvelope 头校验失败。
    PayloadInvalid,
}

impl ControlError {
    /// 稳定 KIND 名（金样本断言与跨语言对照锚点）。
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Truncated { .. } => "Truncated",
            Self::BadVersion { .. } => "BadVersion",
            Self::BadLength { .. } => "BadLength",
            Self::BadKind { .. } => "BadKind",
            Self::ReservedNotZero => "ReservedNotZero",
            Self::FieldInvalid { .. } => "FieldInvalid",
            Self::PayloadInvalid => "PayloadInvalid",
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated { needed, got } => write!(f, "truncated: need {needed}, got {got}"),
            Self::BadVersion { found } => write!(f, "unsupported version {found}"),
            Self::BadLength { got, max } => write!(f, "bad length: got {got}, max {max}"),
            Self::BadKind { found } => write!(f, "unknown kind 0x{found:04X}"),
            Self::ReservedNotZero => write!(f, "reserved field must be zero"),
            Self::FieldInvalid { field, got } => write!(f, "invalid {field}={got}"),
            Self::PayloadInvalid => write!(f, "frame envelope rejected"),
        }
    }
}

impl std::error::Error for ControlError {}

/// 8 字节记录头（契约 §1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordHeader {
    /// 体长（字节）。
    pub body_len: u32,
    /// 消息 kind。
    pub kind: u16,
    /// 头版本（恒 [`PROTOCOL_VERSION`]）。
    pub header_version: u16,
}

impl RecordHeader {
    /// 编码为 8 字节小端。
    #[must_use]
    pub fn encode(self) -> [u8; limit::RECORD_HEADER_LEN] {
        let mut b = [0u8; limit::RECORD_HEADER_LEN];
        b[0..4].copy_from_slice(&self.body_len.to_le_bytes());
        b[4..6].copy_from_slice(&self.kind.to_le_bytes());
        b[6..8].copy_from_slice(&self.header_version.to_le_bytes());
        b
    }

    /// 仅解码并校验记录头（版本、body_len ≥ 1、kind 已知且体长在限内）。
    ///
    /// # Errors
    /// [`ControlError`] 各变体；失败即对端违约。
    pub fn decode(bytes: &[u8]) -> Result<Self, ControlError> {
        if bytes.len() < limit::RECORD_HEADER_LEN {
            return Err(ControlError::Truncated {
                needed: limit::RECORD_HEADER_LEN,
                got: bytes.len(),
            });
        }
        let body_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let kind = u16::from_le_bytes([bytes[4], bytes[5]]);
        let header_version = u16::from_le_bytes([bytes[6], bytes[7]]);
        if header_version != PROTOCOL_VERSION {
            return Err(ControlError::BadVersion {
                found: header_version,
            });
        }
        if body_len == 0 {
            return Err(ControlError::BadLength { got: 0, max: 1 });
        }
        let Some(cap) = limit::body_cap(kind) else {
            return Err(ControlError::BadKind { found: kind });
        };
        if u64::from(body_len) > cap {
            return Err(ControlError::BadLength {
                got: u64::from(body_len),
                max: cap,
            });
        }
        Ok(Self {
            body_len,
            kind,
            header_version,
        })
    }
}

/// HELLO——客户端身份与会话绑定（契约 §2.1，体 32B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hello {
    /// 协议版本（必须 = [`PROTOCOL_VERSION`]）。
    pub proto_ver: u16,
    /// 客户端进程 PID（> 0）。
    pub client_pid: u32,
    /// 会话标识（> 0；服务端可配置期望值）。
    pub session_id: u64,
    /// 客户端随机数（HELLO_ACK 回显锚点）。
    pub client_nonce: u64,
    /// Track 标识（> 0，v0.1 恒 1）。
    pub track_id: u32,
}

/// HELLO_ACK——服务端接受 + challenge 下发（契约 §2.2，体 48B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloAck {
    /// 协议版本。
    pub proto_ver: u16,
    /// 服务端进程 PID（> 0；客户端据此校验，S3）。
    pub server_pid: u32,
    /// 服务端随机数。
    pub server_nonce: u64,
    /// 每连接唯一的 CSPRNG challenge。
    pub challenge: [u8; 32],
}

/// HANDSHAKE_CONFIRM——挑战确认（契约 §2.3，体 48B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeConfirm {
    /// 必须等于 HELLO 的 client_nonce。
    pub client_nonce: u64,
    /// 必须逐字节等于本连接 challenge。
    pub challenge_echo: [u8; 32],
}

/// HEARTBEAT（契约 §2.4，体 16B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heartbeat {
    /// 每连接单调递增计数。
    pub counter: u64,
}

/// FORMAT_ANNOUNCE（契约 §2.5，体 32B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatAnnounce {
    /// 像素格式（envelope 代码）。
    pub format: EnvelopePixelFormat,
    /// 帧宽（> 0）。
    pub width: u16,
    /// 帧高（> 0）。
    pub height: u16,
    /// 帧率 × 1000（> 0）。
    pub fps_milli: u32,
    /// 媒体图配置版本（与后续帧一致）。
    pub graph_version: u64,
    /// 接收端缓冲建议上限（建议值不强制）。
    pub max_frame_bytes: u32,
}

/// 服务健康状态（HEALTH.state）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthState {
    /// 初始化中。
    Init,
    /// 正常服务。
    Serving,
    /// 降级（如丢帧发生）。
    Degraded,
    /// 正在关闭。
    ShuttingDown,
}

impl HealthState {
    fn code(self) -> u16 {
        match self {
            Self::Init => 0,
            Self::Serving => 1,
            Self::Degraded => 2,
            Self::ShuttingDown => 3,
        }
    }

    fn from_code(code: u16) -> Option<Self> {
        match code {
            0 => Some(Self::Init),
            1 => Some(Self::Serving),
            2 => Some(Self::Degraded),
            3 => Some(Self::ShuttingDown),
            _ => None,
        }
    }
}

/// HEALTH（契约 §2.6，体 32B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Health {
    /// 服务状态。
    pub state: HealthState,
    /// 发送队列当前帧数。
    pub backlog_frames: u32,
    /// 累计丢帧。
    pub dropped_total: u64,
    /// 累计送达帧。
    pub delivered_total: u64,
    /// 服务端进程存活时长（ms）。
    pub uptime_ms: u64,
}

/// SHUTDOWN.reason。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    /// 正常退出。
    Normal,
    /// 内部错误。
    InternalError,
    /// 会话拆除。
    SessionTeardown,
    /// 服务重启。
    Restart,
}

impl ShutdownReason {
    fn code(self) -> u32 {
        match self {
            Self::Normal => 1,
            Self::InternalError => 2,
            Self::SessionTeardown => 3,
            Self::Restart => 4,
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::Normal),
            2 => Some(Self::InternalError),
            3 => Some(Self::SessionTeardown),
            4 => Some(Self::Restart),
            _ => None,
        }
    }
}

/// SHUTDOWN（契约 §2.7，体 8B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shutdown {
    /// 关闭原因。
    pub reason: ShutdownReason,
}

/// ERROR（契约 §2.8，体 16B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorMsg {
    /// 错误码（必须 ∈ [`err_code`] 注册表）。
    pub code: u32,
    /// 最后处理的帧 seq（无关时为 0）。
    pub context_seq: u64,
}

/// 控制消息（除 FRAME 外的记录体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMessage {
    /// 握手第一步。
    Hello(Hello),
    /// 握手第二步（服务端）。
    HelloAck(HelloAck),
    /// 握手第三步。
    HandshakeConfirm(HandshakeConfirm),
    /// 心跳。
    Heartbeat(Heartbeat),
    /// 帧流描述。
    FormatAnnounce(FormatAnnounce),
    /// 健康状态。
    Health(Health),
    /// 关闭通知。
    Shutdown(Shutdown),
    /// 错误通告。
    Error(ErrorMsg),
}

/// FRAME 记录：envelope + 完整 payload（契约 §2.9）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRecord<'a> {
    /// 已解码并校验的封装头。
    pub envelope: FrameEnvelope,
    /// 完整 payload（长度恰为 `envelope.payload_len`；禁止只验证头部）。
    pub payload: &'a [u8],
}

/// 一条完整记录（分帧后）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireMessage<'a> {
    /// 帧记录。
    Frame(FrameRecord<'a>),
    /// 控制消息。
    Control(ControlMessage),
}

/// 各控制消息的定长体（字节）。
fn control_body_len(kind: u16) -> Option<usize> {
    use kind::*;
    match kind {
        HELLO => Some(32),
        HELLO_ACK => Some(48),
        HANDSHAKE_CONFIRM => Some(48),
        HEARTBEAT => Some(16),
        FORMAT_ANNOUNCE => Some(32),
        HEALTH => Some(32),
        SHUTDOWN => Some(8),
        ERROR => Some(16),
        _ => None,
    }
}

/// 读小端辅助。
fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn rd64(b: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}

/// 零保留字段检查：`b[range]` 全零，否则 [`ControlError::ReservedNotZero`]。
fn check_reserved_zero(b: &[u8], range: std::ops::Range<usize>) -> Result<(), ControlError> {
    if b[range].iter().any(|&x| x != 0) {
        return Err(ControlError::ReservedNotZero);
    }
    Ok(())
}

/// 控制消息体解码（`kind` 必须是控制 kind）。
fn decode_control_body(kind: u16, b: &[u8]) -> Result<ControlMessage, ControlError> {
    use kind::*;
    let exact = control_body_len(kind).ok_or(ControlError::BadKind { found: kind })?;
    if b.len() < exact {
        return Err(ControlError::Truncated {
            needed: exact,
            got: b.len(),
        });
    }
    if b.len() > exact {
        return Err(ControlError::BadLength {
            got: b.len() as u64,
            max: exact as u64,
        });
    }
    match kind {
        HELLO => {
            let proto_ver = rd16(b, 0);
            if proto_ver != PROTOCOL_VERSION {
                return Err(ControlError::BadVersion { found: proto_ver });
            }
            check_reserved_zero(b, 2..4)?;
            check_reserved_zero(b, 28..32)?;
            let client_pid = rd32(b, 4);
            let session_id = rd64(b, 8);
            let client_nonce = rd64(b, 16);
            let track_id = rd32(b, 24);
            if client_pid == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "client_pid",
                    got: 0,
                });
            }
            if session_id == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "session_id",
                    got: 0,
                });
            }
            if track_id == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "track_id",
                    got: 0,
                });
            }
            Ok(ControlMessage::Hello(Hello {
                proto_ver,
                client_pid,
                session_id,
                client_nonce,
                track_id,
            }))
        }
        HELLO_ACK => {
            let proto_ver = rd16(b, 0);
            if proto_ver != PROTOCOL_VERSION {
                return Err(ControlError::BadVersion { found: proto_ver });
            }
            check_reserved_zero(b, 2..4)?;
            let server_pid = rd32(b, 4);
            if server_pid == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "server_pid",
                    got: 0,
                });
            }
            let server_nonce = rd64(b, 8);
            let mut challenge = [0u8; 32];
            challenge.copy_from_slice(&b[16..48]);
            Ok(ControlMessage::HelloAck(HelloAck {
                proto_ver,
                server_pid,
                server_nonce,
                challenge,
            }))
        }
        HANDSHAKE_CONFIRM => {
            let client_nonce = rd64(b, 0);
            let mut challenge_echo = [0u8; 32];
            challenge_echo.copy_from_slice(&b[8..40]);
            check_reserved_zero(b, 40..48)?;
            Ok(ControlMessage::HandshakeConfirm(HandshakeConfirm {
                client_nonce,
                challenge_echo,
            }))
        }
        HEARTBEAT => {
            let counter = rd64(b, 0);
            check_reserved_zero(b, 8..16)?;
            Ok(ControlMessage::Heartbeat(Heartbeat { counter }))
        }
        FORMAT_ANNOUNCE => {
            let format =
                EnvelopePixelFormat::from_code(rd16(b, 0)).ok_or(ControlError::FieldInvalid {
                    field: "pixel_format",
                    got: u64::from(rd16(b, 0)),
                })?;
            let width = rd16(b, 2);
            let height = rd16(b, 4);
            check_reserved_zero(b, 6..8)?;
            let fps_milli = rd32(b, 8);
            let graph_version = rd64(b, 12);
            let max_frame_bytes = rd32(b, 20);
            check_reserved_zero(b, 24..32)?;
            if width == 0 || height == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "dimensions",
                    got: u64::from(width) | u64::from(height),
                });
            }
            if fps_milli == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "fps_milli",
                    got: 0,
                });
            }
            if max_frame_bytes == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "max_frame_bytes",
                    got: 0,
                });
            }
            Ok(ControlMessage::FormatAnnounce(FormatAnnounce {
                format,
                width,
                height,
                fps_milli,
                graph_version,
                max_frame_bytes,
            }))
        }
        HEALTH => {
            let state = HealthState::from_code(rd16(b, 0)).ok_or(ControlError::FieldInvalid {
                field: "state",
                got: u64::from(rd16(b, 0)),
            })?;
            check_reserved_zero(b, 2..4)?;
            Ok(ControlMessage::Health(Health {
                state,
                backlog_frames: rd32(b, 4),
                dropped_total: rd64(b, 8),
                delivered_total: rd64(b, 16),
                uptime_ms: rd64(b, 24),
            }))
        }
        SHUTDOWN => {
            let reason =
                ShutdownReason::from_code(rd32(b, 0)).ok_or(ControlError::FieldInvalid {
                    field: "reason",
                    got: u64::from(rd32(b, 0)),
                })?;
            check_reserved_zero(b, 4..8)?;
            Ok(ControlMessage::Shutdown(Shutdown { reason }))
        }
        ERROR => {
            let code = rd32(b, 0);
            if err_code::name(code).is_none() {
                return Err(ControlError::FieldInvalid {
                    field: "error_code",
                    got: u64::from(code),
                });
            }
            check_reserved_zero(b, 4..8)?;
            Ok(ControlMessage::Error(ErrorMsg {
                code,
                context_seq: rd64(b, 8),
            }))
        }
        _ => Err(ControlError::BadKind { found: kind }),
    }
}

/// 仅解码记录头（对 `bytes[0..8]`）。
///
/// # Errors
/// [`ControlError`]——见 [`RecordHeader::decode`]。
pub fn decode_record_header(bytes: &[u8]) -> Result<RecordHeader, ControlError> {
    RecordHeader::decode(bytes)
}

/// 解码一条完整记录（8B 头 + 体），含 FrameEnvelope 几何校验与
/// payload 绑定检查（`body_len - 96 == payload_len` 恰等）。
///
/// **禁止只验证头部**：返回的 [`FrameRecord`] 携带完整 payload 引用。
///
/// # Errors
/// [`ControlError`] 各变体；任何违规即 fail-closed（调用方应 ERROR+断连）。
pub fn decode_record(bytes: &[u8]) -> Result<WireMessage<'_>, ControlError> {
    let header = RecordHeader::decode(bytes)?;
    let body_start = limit::RECORD_HEADER_LEN;
    let body_end = body_start + header.body_len as usize; // body_len ≤ 32MiB+96，usize 溢出不可达
    if bytes.len() < body_end {
        return Err(ControlError::Truncated {
            needed: body_end,
            got: bytes.len(),
        });
    }
    let body = &bytes[body_start..body_end];
    if header.kind == kind::FRAME {
        if body.len() < HEADER_SIZE_V1 {
            return Err(ControlError::BadLength {
                got: body.len() as u64,
                max: HEADER_SIZE_V1 as u64,
            });
        }
        let envelope = FrameEnvelope::decode_header(&body[..HEADER_SIZE_V1])
            .map_err(|_| ControlError::PayloadInvalid)?;
        let payload = &body[HEADER_SIZE_V1..];
        if payload.len() != envelope.payload_len as usize {
            return Err(ControlError::BadLength {
                got: payload.len() as u64,
                max: u64::from(envelope.payload_len),
            });
        }
        Ok(WireMessage::Frame(FrameRecord { envelope, payload }))
    } else {
        Ok(WireMessage::Control(decode_control_body(
            header.kind,
            body,
        )?))
    }
}

/// 控制消息编码（追加 8B 头 + 体到 `out`）。
///
/// # Errors
/// 版本不符、字段非法（PID/session/track 为零等）时返回 [`ControlError`]。
pub fn encode_control(msg: &ControlMessage, out: &mut Vec<u8>) -> Result<(), ControlError> {
    use kind::*;
    let (kind_code, body): (u16, Vec<u8>) = match msg {
        ControlMessage::Hello(h) => {
            if h.proto_ver != PROTOCOL_VERSION {
                return Err(ControlError::BadVersion { found: h.proto_ver });
            }
            if h.client_pid == 0 || h.session_id == 0 || h.track_id == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "hello identity",
                    got: u64::from(h.client_pid) | h.session_id | u64::from(h.track_id),
                });
            }
            let mut b = Vec::with_capacity(32);
            b.extend_from_slice(&h.proto_ver.to_le_bytes());
            b.extend_from_slice(&0u16.to_le_bytes());
            b.extend_from_slice(&h.client_pid.to_le_bytes());
            b.extend_from_slice(&h.session_id.to_le_bytes());
            b.extend_from_slice(&h.client_nonce.to_le_bytes());
            b.extend_from_slice(&h.track_id.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            (HELLO, b)
        }
        ControlMessage::HelloAck(a) => {
            if a.proto_ver != PROTOCOL_VERSION {
                return Err(ControlError::BadVersion { found: a.proto_ver });
            }
            if a.server_pid == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "server_pid",
                    got: 0,
                });
            }
            let mut b = Vec::with_capacity(48);
            b.extend_from_slice(&a.proto_ver.to_le_bytes());
            b.extend_from_slice(&0u16.to_le_bytes());
            b.extend_from_slice(&a.server_pid.to_le_bytes());
            b.extend_from_slice(&a.server_nonce.to_le_bytes());
            b.extend_from_slice(&a.challenge);
            (HELLO_ACK, b)
        }
        ControlMessage::HandshakeConfirm(c) => {
            let mut b = Vec::with_capacity(48);
            b.extend_from_slice(&c.client_nonce.to_le_bytes());
            b.extend_from_slice(&c.challenge_echo);
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            (HANDSHAKE_CONFIRM, b)
        }
        ControlMessage::Heartbeat(hb) => {
            let mut b = Vec::with_capacity(16);
            b.extend_from_slice(&hb.counter.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            (HEARTBEAT, b)
        }
        ControlMessage::FormatAnnounce(fa) => {
            if fa.width == 0 || fa.height == 0 || fa.fps_milli == 0 || fa.max_frame_bytes == 0 {
                return Err(ControlError::FieldInvalid {
                    field: "announce fields",
                    got: u64::from(fa.width) | u64::from(fa.fps_milli),
                });
            }
            let mut b = Vec::with_capacity(32);
            b.extend_from_slice(&fa.format.code().to_le_bytes());
            b.extend_from_slice(&fa.width.to_le_bytes());
            b.extend_from_slice(&fa.height.to_le_bytes());
            b.extend_from_slice(&0u16.to_le_bytes());
            b.extend_from_slice(&fa.fps_milli.to_le_bytes());
            b.extend_from_slice(&fa.graph_version.to_le_bytes());
            b.extend_from_slice(&fa.max_frame_bytes.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            (FORMAT_ANNOUNCE, b)
        }
        ControlMessage::Health(h) => {
            let mut b = Vec::with_capacity(32);
            b.extend_from_slice(&h.state.code().to_le_bytes());
            b.extend_from_slice(&0u16.to_le_bytes());
            b.extend_from_slice(&h.backlog_frames.to_le_bytes());
            b.extend_from_slice(&h.dropped_total.to_le_bytes());
            b.extend_from_slice(&h.delivered_total.to_le_bytes());
            b.extend_from_slice(&h.uptime_ms.to_le_bytes());
            (HEALTH, b)
        }
        ControlMessage::Shutdown(s) => {
            let mut b = Vec::with_capacity(8);
            b.extend_from_slice(&s.reason.code().to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            (SHUTDOWN, b)
        }
        ControlMessage::Error(e) => {
            if err_code::name(e.code).is_none() {
                return Err(ControlError::FieldInvalid {
                    field: "error_code",
                    got: u64::from(e.code),
                });
            }
            let mut b = Vec::with_capacity(16);
            b.extend_from_slice(&e.code.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&e.context_seq.to_le_bytes());
            (ERROR, b)
        }
    };
    let header = RecordHeader {
        body_len: body.len().try_into().map_err(|_| ControlError::BadLength {
            got: u64::MAX,
            max: 0,
        })?,
        kind: kind_code,
        header_version: PROTOCOL_VERSION,
    };
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(&body);
    Ok(())
}

/// 帧记录编码（追加 8B 头 + 96B envelope 头 + payload 到 `out`）。
///
/// payload 长度必须恰等于 `envelope.payload_len`；超 [`limit::MAX_FRAME_PAYLOAD`]
/// 即拒。envelope 编码失败（几何非法）即拒。
///
/// # Errors
/// [`ControlError::BadLength`] / [`ControlError::PayloadInvalid`]。
pub fn encode_frame(
    envelope: &FrameEnvelope,
    payload: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), ControlError> {
    if payload.len() != envelope.payload_len as usize {
        return Err(ControlError::BadLength {
            got: payload.len() as u64,
            max: u64::from(envelope.payload_len),
        });
    }
    if payload.len() > limit::MAX_FRAME_PAYLOAD as usize {
        return Err(ControlError::BadLength {
            got: payload.len() as u64,
            max: u64::from(limit::MAX_FRAME_PAYLOAD),
        });
    }
    let header96 = envelope
        .encode_header()
        .map_err(|_| ControlError::PayloadInvalid)?;
    let header = RecordHeader {
        body_len: (HEADER_SIZE_V1 + payload.len()) as u32, // ≤ 上限已验，溢出不可达
        kind: kind::FRAME,
        header_version: PROTOCOL_VERSION,
    };
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(&header96);
    out.extend_from_slice(payload);
    Ok(())
}
