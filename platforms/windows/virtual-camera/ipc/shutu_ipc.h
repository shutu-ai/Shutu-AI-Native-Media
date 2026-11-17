// Shutu IPC frame input -- shared declarations (M1-T5).
//
// Wire contracts (authoritative, do not restate here):
//   - contracts/ipc/frame-envelope-v0.1-draft.md (FrameEnvelope v1, 96B header)
//   - contracts/ipc/control-v0.1.md              (record framing + handshake)
// Golden vectors (shared with Rust implementation):
//   - tests/contract/golden/frame_envelope_v1.txt  (4 VALID + 13 ERROR)
//   - tests/contract/golden/control_v01.txt
//
// Reference behavior mirrored byte-for-byte and state-for-state from:
//   - runtime/device-bridge/src/control.rs  (codec)
//   - runtime/device-bridge/src/client.rs   (connect/handshake/run-loop)
//   - runtime/media-core/src/envelope.rs    (decode + geometry validation)
//
// Rules honored here (AGENTS.md sec 5 / ADR-012 S1-S7 / M1-T4 P1 lessons):
//   - Fail-closed: any protocol violation ends the connection.
//   - No unbounded waits: synchronous I/O + bounded deadlines + try-lock only
//     in the MF callback path (P1-2 lesson: no CancelIo / no overlapped).
//   - Server identity verified BEFORE any application-layer message (S3).

#ifndef SHUTU_IPC_H
#define SHUTU_IPC_H

#include <cstdint>
#include <cstddef>
#include <cstring>

namespace shutu_ipc {

// ---------------------------------------------------------------------------
// FrameEnvelope v1 constants (envelope.rs mirror)
// ---------------------------------------------------------------------------

constexpr size_t kEnvelopeHeaderSize = 96;      // HEADER_SIZE_V1
constexpr size_t kMaxPlanes = 4;                // MAX_PLANES
constexpr size_t kPlaneTableOffset = 64;
constexpr uint16_t kEnvelopeVersion = 1;        // HEADER_VERSION_V1
constexpr uint16_t kPixelFormatNv12 = 1;
constexpr uint16_t kPixelFormatBgra = 2;

// Plane layout entry (stride/offset pair).
struct PlaneLayout {
    uint32_t stride;
    uint32_t offset;
};

// Decoded + validated FrameEnvelope header.
struct DecodedEnvelope {
    uint64_t seq;
    uint64_t generation;
    uint64_t pts_ns;
    uint64_t duration_ns;
    uint64_t graph_version;
    uint16_t pixel_format;      // kPixelFormatNv12 / kPixelFormatBgra
    uint16_t plane_count;
    uint16_t width;
    uint16_t height;
    uint32_t payload_len;
    PlaneLayout planes[kMaxPlanes];
};

// 13 stable error-kind names -- golden-vector assertion anchors.
// Order matches envelope.rs error_kind() registry; keep stable.
enum class EnvelopeErr : int {
    None = -1,
    Truncated = 0,              // input shorter than 96B
    InvalidMagic,               // magic != "SVFE"
    UnsupportedVersion,         // header version != 1
    BadFlags,                   // reserved flags != 0
    BadHeaderSize,              // header_size != 96
    UnknownPixelFormat,         // pixel_format code not in {1, 2}
    InvalidPlaneCount,          // plane_count != format's required count
    InvalidDimensions,          // width or height == 0
    TrailingPlaneDataNotZero,   // unused plane slot != zero
    PlaneStrideTooSmall,        // stride < format formula minimum
    PlaneOrdering,              // later plane offset intrudes earlier plane
    PlaneOverflow,              // plane size arithmetic overflow (checked math)
    PayloadTooShort,            // payload_len < layout-required minimum
    kCount
};

// Stable name for golden-vector cross-language assertions. Never null.
const char* EnvelopeErrName(EnvelopeErr e);

// Decode + fully validate a 96B FrameEnvelope header (envelope.rs mirror;
// field-by-field little-endian reads -- never reinterpret_cast an unpacked
// struct). On success returns false and fills *out.
// On failure returns true and fills *err with the stable error kind.
bool DecodeEnvelope(const uint8_t* bytes, size_t len,
                    DecodedEnvelope* out, EnvelopeErr* err);

// ---------------------------------------------------------------------------
// control-v0.1 constants (control.rs mirror)
// ---------------------------------------------------------------------------

constexpr uint16_t kProtocolVersion = 1;
constexpr size_t kRecordHeaderLen = 8;
constexpr uint32_t kMaxControlBody = 4096;
constexpr uint32_t kMaxFramePayload = 33554432u;               // 32 MiB
constexpr uint64_t kMaxFrameBody = kEnvelopeHeaderSize + (uint64_t)kMaxFramePayload;

// Record KIND registry (contract sec 2).
enum class Kind : uint16_t {
    Frame = 0x0001,
    Hello = 0x0101,
    HelloAck = 0x0102,
    HandshakeConfirm = 0x0103,
    Heartbeat = 0x0104,
    FormatAnnounce = 0x0105,
    Health = 0x0106,
    Shutdown = 0x0107,
    Error = 0x0108,
};

// Online error codes (contract sec 4; stable names are the cross-language anchor).
enum class ErrCode : uint32_t {
    BadVersion = 0x00010001,
    BadLength = 0x00010002,
    BadKind = 0x00010003,
    NotHandshaked = 0x00010004,
    RateLimited = 0x00010005,
    SeqReplay = 0x00010006,
    StaleGeneration = 0x00010007,
    PayloadInvalid = 0x00010008,
    FormatMismatch = 0x00010009,
    SessionMismatch = 0x0001000A,
    ChallengeMismatch = 0x0001000B,
    IdentityMismatch = 0x0001000C,
    Internal = 0x000100FF,
};
const char* ErrCodeName(uint32_t code);   // nullptr for unknown codes

// Stable control-layer error-kind names (control.rs ControlError::kind()).
enum class ControlErr : int {
    None = -1,
    Truncated = 0,
    BadVersion,
    BadLength,
    BadKind,
    ReservedNotZero,
    FieldInvalid,
    PayloadInvalid,
    kCount
};
const char* ControlErrName(ControlErr e);

// Decoded control messages (only what a client consumes or produces).
struct HelloMsg {
    uint16_t proto_ver;
    uint32_t client_pid;
    uint64_t session_id;
    uint64_t client_nonce;
    uint32_t track_id;
};
struct HelloAckMsg {
    uint16_t proto_ver;
    uint32_t server_pid;
    uint64_t server_nonce;
    uint8_t challenge[32];
};
struct HeartbeatMsg {
    uint64_t counter;
};
struct FormatAnnounceMsg {
    uint16_t format;         // envelope pixel-format code
    uint16_t width;
    uint16_t height;
    uint32_t fps_milli;
    uint64_t graph_version;
    uint32_t max_frame_bytes;
};
struct HealthMsg {
    uint16_t state;          // 0=Init 1=Serving 2=Degraded 3=ShuttingDown
    uint32_t backlog_frames;
    uint64_t dropped_total;
    uint64_t delivered_total;
    uint64_t uptime_ms;
};
struct ShutdownMsg {
    uint32_t reason;         // 1=Normal 2=InternalError 3=SessionTeardown 4=Restart
};

// A decoded record (framed by 8B record header).
struct Record {
    Kind kind;
    // Control-message payloads (valid per kind; zero-init otherwise).
    HelloMsg hello;
    HelloAckMsg hello_ack;
    HeartbeatMsg heartbeat;
    FormatAnnounceMsg announce;
    HealthMsg health;
    ShutdownMsg shutdown;
    uint32_t error_code;         // Kind::Error
    uint64_t error_context_seq;  // Kind::Error
    // Frame record (Kind::Frame): decoded envelope + payload view.
    DecodedEnvelope envelope;
    const uint8_t* frame_payload;  // points into caller's buffer (borrowed)
    uint32_t frame_payload_len;
};

// Decode a full record (8B header + body). `bytes` must contain exactly
// one complete record starting at offset 0; use RecordFramer to accumulate
// the byte stream. frame_payload (if any) borrows from `bytes`.
// Returns true and fills *err on protocol violation (fail-closed).
bool DecodeRecord(const uint8_t* bytes, size_t len, Record* out, ControlErr* err);

// Encoders (client-side outbound messages). Append exactly
// kRecordHeaderLen + body bytes. Return false on invariant violation.
bool EncodeHello(const HelloMsg& m, uint8_t* out, size_t cap, size_t* written);
bool EncodeHandshakeConfirm(uint64_t client_nonce, const uint8_t challenge[32],
                            uint8_t* out, size_t cap, size_t* written);
bool EncodeHeartbeat(uint64_t counter, uint8_t* out, size_t cap, size_t* written);

// Record-header encode (8B LE: body_len u32, kind u16, header_version u16).
void EncodeRecordHeader(uint32_t body_len, uint16_t kind,
                        uint8_t* out /* >= kRecordHeaderLen */);

// ---------------------------------------------------------------------------
// Client policy / stats
// ---------------------------------------------------------------------------

// Connection phases (client state machine).
enum class Phase : int {
    Idle = 0,        // not started or stopped
    BackingOff,      // waiting before (re)connect attempt
    Connecting,      // shell is creating the pipe handle / verifying identity
    Handshaking,     // HELLO -> HELLO_ACK -> CONFIRM in flight
    Serving,         // frames flowing
};

// Aggregate client health as observed by the media path.
enum class Health : int {
    Placeholder = 0, // IPC input never produced a frame (disconnected etc.)
    Live,            // IPC frames flowing
    Degraded,        // was Live, connection lost -- placeholder in effect
};

struct ClientConfig {
    const wchar_t* pipe_full_name;      // L"\\.\pipe\shutu-vcam-frame-v1"
    const wchar_t* server_image_name;   // required identity hint, e.g. L"pipe-server.exe"
    uint64_t session_id;                // HELLO session_id (>0); default 1
    uint32_t track_id;                  // HELLO track_id (>0); default 1
    uint32_t handshake_timeout_ms;      // per-step bound; default 5000
    uint32_t heartbeat_interval_ms;     // client HB cadence; default 2000 (< handshake_timeout)
    uint32_t record_read_timeout_ms;    // per-record read bound; default 10000
    uint32_t connect_retry_count;       // attempts per connect window; default 40
    uint32_t connect_retry_interval_ms; // default 25
    uint32_t reconnect_backoff_ms;      // between windows; default 1000
    uint32_t resync_after_consecutive_rejects; // anchor self-heal valve; default 90
};

void DefaultConfig(const wchar_t* pipe_full_name, const wchar_t* server_image_name,
                   ClientConfig* out);

// Cumulative stats (preserved across reconnects, mirroring client.rs ClientStats).
struct ClientStats {
    uint64_t delivered_total;      // frames accepted (anchor passed)
    uint64_t invalid_total;        // frames rejected by anchor
    uint64_t corrupt_total;        // record/envelope decode failures
    uint64_t bytes_total;          // frame record bytes (8B + body)
    uint32_t reconnects;           // completed disconnect->connect cycles
    uint32_t anchor_resets;        // resync-valve firings (policy deviation, logged)
    uint64_t last_generation;
    uint64_t last_seq;
    uint64_t placeholders_served;  // MF callback fallbacks to synthetic frame
    uint64_t redelivered;          // callback re-copies of the same staged seq
    uint64_t budget_violations;    // >10ms callback copies
    uint64_t identity_checks_denied;  // S3-1 fail-open (OpenProcess denied cross-token)
};

// ---------------------------------------------------------------------------
// M1-T6 perf (goal sec 6): media-path latency snapshot
// ---------------------------------------------------------------------------

// Percentile snapshot over a fixed-capacity latency ring (see IpcFrameInput::
// copy_perf). Times are NANOSECONDS of the stage TryCopyLatest span as seen
// by the MF callback (mutex wait + row copy; excludes MF buffer alloc work).
struct PerfSnapshot {
    uint64_t count = 0;   // samples currently in the ring
    double ns_p50 = 0.0;
    double ns_p95 = 0.0;
    double ns_p99 = 0.0;
    uint64_t ns_max = 0;
};

// Nearest-rank percentile over a SORTED-ascending ns array. q in [0,1].
inline double SortedNsPercentile(const uint64_t* sorted, size_t n, double q) {
    if (n == 0) {
        return 0.0;
    }
    if (q < 0.0) {
        q = 0.0;
    }
    if (q > 1.0) {
        q = 1.0;
    }
    size_t idx = (size_t)(q * (double)(n - 1) + 0.5);
    if (idx >= n) {
        idx = n - 1;
    }
    return (double)sorted[idx];
}

// Build a snapshot from a SORTED-ascending ns array.
inline PerfSnapshot MakePerfSnapshot(const uint64_t* sorted, size_t n) {
    PerfSnapshot p;
    p.count = n;
    p.ns_p50 = SortedNsPercentile(sorted, n, 0.50);
    p.ns_p95 = SortedNsPercentile(sorted, n, 0.95);
    p.ns_p99 = SortedNsPercentile(sorted, n, 0.99);
    p.ns_max = (n > 0) ? sorted[n - 1] : 0;
    return p;
}

}  // namespace shutu_ipc

#endif  // SHUTU_IPC_H
