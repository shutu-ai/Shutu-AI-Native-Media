// control-v0.1 record codec (M1-T5).
//
// Mirror of runtime/device-bridge/src/control.rs: decode_record /
// decode_control_body / encode_control (client-side subset). Fail-closed:
// any version/length/kind/reserved/field violation returns a stable
// ControlErr -- callers treat it as a server protocol violation.

#include "shutu_ipc.h"

namespace shutu_ipc {

namespace {

uint16_t Rd16(const uint8_t* b, size_t off) {
    return (uint16_t)((uint16_t)b[off] | ((uint16_t)b[off + 1] << 8));
}
uint32_t Rd32(const uint8_t* b, size_t off) {
    return (uint32_t)b[off] | ((uint32_t)b[off + 1] << 8) |
           ((uint32_t)b[off + 2] << 16) | ((uint32_t)b[off + 3] << 24);
}
uint64_t Rd64(const uint8_t* b, size_t off) {
    uint64_t v = 0;
    for (size_t i = 0; i < 8; ++i) {
        v |= ((uint64_t)b[off + i]) << (8 * i);
    }
    return v;
}
void Wr16(uint8_t* b, size_t off, uint16_t v) {
    b[off] = (uint8_t)(v & 0xFF);
    b[off + 1] = (uint8_t)(v >> 8);
}
void Wr32(uint8_t* b, size_t off, uint32_t v) {
    for (size_t i = 0; i < 4; ++i) {
        b[off + i] = (uint8_t)((v >> (8 * i)) & 0xFF);
    }
}
void Wr64(uint8_t* b, size_t off, uint64_t v) {
    for (size_t i = 0; i < 8; ++i) {
        b[off + i] = (uint8_t)((v >> (8 * i)) & 0xFF);
    }
}

bool RangeZero(const uint8_t* b, size_t from, size_t to) {
    for (size_t i = from; i < to; ++i) {
        if (b[i] != 0) {
            return false;
        }
    }
    return true;
}

// Exact control-body length per kind (control_body_len mirror).
bool ControlBodyLen(Kind kind, size_t* len) {
    switch (kind) {
        case Kind::Hello:            *len = 32; return true;
        case Kind::HelloAck:         *len = 48; return true;
        case Kind::HandshakeConfirm: *len = 48; return true;
        case Kind::Heartbeat:        *len = 16; return true;
        case Kind::FormatAnnounce:   *len = 32; return true;
        case Kind::Health:           *len = 32; return true;
        case Kind::Shutdown:         *len = 8;  return true;
        case Kind::Error:            *len = 16; return true;
        default:                     return false;
    }
}

// Per-kind body cap (limit::body_cap mirror).
bool BodyCap(Kind kind, uint64_t* cap) {
    if (kind == Kind::Frame) {
        *cap = kMaxFrameBody;
        return true;
    }
    size_t len = 0;
    if (ControlBodyLen(kind, &len)) {
        *cap = kMaxControlBody;
        return true;
    }
    return false;
}

ControlErr DecodeControlBody(Kind kind, const uint8_t* b, size_t len, Record* out) {
    size_t exact = 0;
    if (!ControlBodyLen(kind, &exact)) {
        return ControlErr::BadKind;
    }
    if (len < exact) {
        return ControlErr::Truncated;
    }
    if (len > exact) {
        return ControlErr::BadLength;
    }
    switch (kind) {
        case Kind::Hello: {
            const uint16_t pv = Rd16(b, 0);
            if (pv != kProtocolVersion) {
                return ControlErr::BadVersion;
            }
            if (!RangeZero(b, 2, 4) || !RangeZero(b, 28, 32)) {
                return ControlErr::ReservedNotZero;
            }
            out->hello.proto_ver = pv;
            out->hello.client_pid = Rd32(b, 4);
            out->hello.session_id = Rd64(b, 8);
            out->hello.client_nonce = Rd64(b, 16);
            out->hello.track_id = Rd32(b, 24);
            if (out->hello.client_pid == 0 || out->hello.session_id == 0 ||
                out->hello.track_id == 0) {
                return ControlErr::FieldInvalid;
            }
            return ControlErr::None;
        }
        case Kind::HelloAck: {
            const uint16_t pv = Rd16(b, 0);
            if (pv != kProtocolVersion) {
                return ControlErr::BadVersion;
            }
            if (!RangeZero(b, 2, 4)) {
                return ControlErr::ReservedNotZero;
            }
            out->hello_ack.proto_ver = pv;
            out->hello_ack.server_pid = Rd32(b, 4);
            out->hello_ack.server_nonce = Rd64(b, 8);
            for (size_t i = 0; i < 32; ++i) {
                out->hello_ack.challenge[i] = b[16 + i];
            }
            if (out->hello_ack.server_pid == 0) {
                return ControlErr::FieldInvalid;
            }
            return ControlErr::None;
        }
        case Kind::HandshakeConfirm: {
            // Client never consumes CONFIRM; decode strictly anyway (direction
            // violations must be detectable at the codec layer too).
            if (!RangeZero(b, 40, 48)) {
                return ControlErr::ReservedNotZero;
            }
            return ControlErr::None;
        }
        case Kind::Heartbeat: {
            if (!RangeZero(b, 8, 16)) {
                return ControlErr::ReservedNotZero;
            }
            out->heartbeat.counter = Rd64(b, 0);
            return ControlErr::None;
        }
        case Kind::FormatAnnounce: {
            const uint16_t fmt = Rd16(b, 0);
            if (fmt != kPixelFormatNv12 && fmt != kPixelFormatBgra) {
                return ControlErr::FieldInvalid;
            }
            if (!RangeZero(b, 6, 8) || !RangeZero(b, 24, 32)) {
                return ControlErr::ReservedNotZero;
            }
            out->announce.format = fmt;
            out->announce.width = Rd16(b, 2);
            out->announce.height = Rd16(b, 4);
            out->announce.fps_milli = Rd32(b, 8);
            out->announce.graph_version = Rd64(b, 12);
            out->announce.max_frame_bytes = Rd32(b, 20);
            if (out->announce.width == 0 || out->announce.height == 0 ||
                out->announce.fps_milli == 0 || out->announce.max_frame_bytes == 0) {
                return ControlErr::FieldInvalid;
            }
            return ControlErr::None;
        }
        case Kind::Health: {
            const uint16_t st = Rd16(b, 0);
            if (st > 3) {
                return ControlErr::FieldInvalid;
            }
            if (!RangeZero(b, 2, 4)) {
                return ControlErr::ReservedNotZero;
            }
            out->health.state = st;
            out->health.backlog_frames = Rd32(b, 4);
            out->health.dropped_total = Rd64(b, 8);
            out->health.delivered_total = Rd64(b, 16);
            out->health.uptime_ms = Rd64(b, 24);
            return ControlErr::None;
        }
        case Kind::Shutdown: {
            const uint32_t reason = Rd32(b, 0);
            if (reason < 1 || reason > 4) {
                return ControlErr::FieldInvalid;
            }
            if (!RangeZero(b, 4, 8)) {
                return ControlErr::ReservedNotZero;
            }
            out->shutdown.reason = reason;
            return ControlErr::None;
        }
        case Kind::Error: {
            const uint32_t code = Rd32(b, 0);
            if (ErrCodeName(code) == nullptr) {
                return ControlErr::FieldInvalid;
            }
            if (!RangeZero(b, 4, 8)) {
                return ControlErr::ReservedNotZero;
            }
            out->error_code = code;
            out->error_context_seq = Rd64(b, 8);
            return ControlErr::None;
        }
        default:
            return ControlErr::BadKind;
    }
}

}  // namespace

const char* ControlErrName(ControlErr e) {
    switch (e) {
        case ControlErr::Truncated:       return "Truncated";
        case ControlErr::BadVersion:      return "BadVersion";
        case ControlErr::BadLength:       return "BadLength";
        case ControlErr::BadKind:         return "BadKind";
        case ControlErr::ReservedNotZero: return "ReservedNotZero";
        case ControlErr::FieldInvalid:    return "FieldInvalid";
        case ControlErr::PayloadInvalid:  return "PayloadInvalid";
        default:                          return "None";
    }
}

const char* ErrCodeName(uint32_t code) {
    switch (code) {
        case 0x00010001: return "BadVersion";
        case 0x00010002: return "BadLength";
        case 0x00010003: return "BadKind";
        case 0x00010004: return "NotHandshaked";
        case 0x00010005: return "RateLimited";
        case 0x00010006: return "SeqReplay";
        case 0x00010007: return "StaleGeneration";
        case 0x00010008: return "PayloadInvalid";
        case 0x00010009: return "FormatMismatch";
        case 0x0001000A: return "SessionMismatch";
        case 0x0001000B: return "ChallengeMismatch";
        case 0x0001000C: return "IdentityMismatch";
        case 0x000100FF: return "Internal";
        default:         return nullptr;
    }
}

void EncodeRecordHeader(uint32_t body_len, uint16_t kind, uint8_t* out) {
    Wr32(out, 0, body_len);
    Wr16(out, 4, kind);
    Wr16(out, 6, kProtocolVersion);
}

bool DecodeRecord(const uint8_t* bytes, size_t len, Record* out, ControlErr* err) {
    if (err == nullptr || out == nullptr) {
        return true;
    }
    *err = ControlErr::None;
    std::memset(out, 0, sizeof(*out));
    out->frame_payload = nullptr;

    if (len < kRecordHeaderLen) {
        *err = ControlErr::Truncated;
        return true;
    }
    const uint32_t body_len = Rd32(bytes, 0);
    const uint16_t kind_raw = Rd16(bytes, 4);
    const uint16_t hver = Rd16(bytes, 6);
    if (hver != kProtocolVersion) {
        *err = ControlErr::BadVersion;
        return true;
    }
    if (body_len == 0) {
        *err = ControlErr::BadLength;
        return true;
    }
    uint64_t cap = 0;
    if (!BodyCap(static_cast<Kind>(kind_raw), &cap)) {
        *err = ControlErr::BadKind;
        return true;
    }
    if ((uint64_t)body_len > cap) {
        *err = ControlErr::BadLength;
        return true;
    }
    const size_t body_start = kRecordHeaderLen;
    const size_t body_end = body_start + (size_t)body_len;
    if (len < body_end) {
        *err = ControlErr::Truncated;
        return true;
    }
    const uint8_t* body = bytes + body_start;
    const Kind kind = static_cast<Kind>(kind_raw);
    out->kind = kind;

    if (kind == Kind::Frame) {
        if (body_len < kEnvelopeHeaderSize) {
            *err = ControlErr::BadLength;
            return true;
        }
        EnvelopeErr eerr = EnvelopeErr::None;
        if (DecodeEnvelope(body, kEnvelopeHeaderSize, &out->envelope, &eerr)) {
            *err = ControlErr::PayloadInvalid;
            return true;
        }
        const uint32_t payload_len = body_len - (uint32_t)kEnvelopeHeaderSize;
        if (payload_len != out->envelope.payload_len) {
            *err = ControlErr::BadLength;
            return true;
        }
        out->frame_payload = body + kEnvelopeHeaderSize;
        out->frame_payload_len = payload_len;
        return false;
    }
    *err = DecodeControlBody(kind, body, body_len, out);
    return *err != ControlErr::None;
}

bool EncodeHello(const HelloMsg& m, uint8_t* out, size_t cap, size_t* written) {
    if (cap < kRecordHeaderLen + 32 || out == nullptr || written == nullptr) {
        return false;
    }
    if (m.proto_ver != kProtocolVersion || m.client_pid == 0 ||
        m.session_id == 0 || m.track_id == 0) {
        return false;
    }
    EncodeRecordHeader(32, (uint16_t)Kind::Hello, out);
    uint8_t* b = out + kRecordHeaderLen;
    Wr16(b, 0, m.proto_ver);
    Wr16(b, 2, 0);
    Wr32(b, 4, m.client_pid);
    Wr64(b, 8, m.session_id);
    Wr64(b, 16, m.client_nonce);
    Wr32(b, 24, m.track_id);
    Wr32(b, 28, 0);
    *written = kRecordHeaderLen + 32;
    return true;
}

bool EncodeHandshakeConfirm(uint64_t client_nonce, const uint8_t challenge[32],
                            uint8_t* out, size_t cap, size_t* written) {
    if (cap < kRecordHeaderLen + 48 || out == nullptr || written == nullptr ||
        challenge == nullptr) {
        return false;
    }
    EncodeRecordHeader(48, (uint16_t)Kind::HandshakeConfirm, out);
    uint8_t* b = out + kRecordHeaderLen;
    Wr64(b, 0, client_nonce);
    for (size_t i = 0; i < 32; ++i) {
        b[8 + i] = challenge[i];
    }
    Wr64(b, 40, 0);
    *written = kRecordHeaderLen + 48;
    return true;
}

bool EncodeHeartbeat(uint64_t counter, uint8_t* out, size_t cap, size_t* written) {
    if (cap < kRecordHeaderLen + 16 || out == nullptr || written == nullptr) {
        return false;
    }
    EncodeRecordHeader(16, (uint16_t)Kind::Heartbeat, out);
    uint8_t* b = out + kRecordHeaderLen;
    Wr64(b, 0, counter);
    Wr64(b, 8, 0);
    *written = kRecordHeaderLen + 16;
    return true;
}

}  // namespace shutu_ipc
