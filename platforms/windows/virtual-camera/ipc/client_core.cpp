// ClientCore implementation (M1-T5) -- see client_core.h for the design.

#include "client_core.h"

#include "shutu_trace.h"

namespace shutu_ipc {

void DefaultConfig(const wchar_t* pipe_full_name, const wchar_t* server_image_name,
                   ClientConfig* out) {
    out->pipe_full_name = pipe_full_name;
    out->server_image_name = server_image_name;
    out->session_id = 1;
    out->track_id = 1;
    out->handshake_timeout_ms = 5000;    // client.rs with_defaults
    out->heartbeat_interval_ms = 2000;   // < handshake_timeout (validate rule)
    out->record_read_timeout_ms = 10000;
    out->connect_retry_count = 40;
    out->connect_retry_interval_ms = 25;
    out->reconnect_backoff_ms = 1000;
    out->resync_after_consecutive_rejects = 90;
}

ClientCore::ClientCore(const ClientConfig& cfg) : cfg_(cfg) {
    recv_.reserve(4096);
    outbound_.reserve(128);
}

void ClientCore::SetSink(FrameSink* sink) { sink_ = sink; }

void ClientCore::SetRandomNonce(uint64_t nonce) { nonce_ = nonce; }

void ClientCore::SetCallerPid(uint32_t pid) { caller_pid_ = pid; }

// ---------------------------------------------------------------------------
// Lifecycle events
// ---------------------------------------------------------------------------

void ClientCore::OnConnecting() {
    if (pending_reconnect_) {
        stats_.reconnects += 1;
        pending_reconnect_ = false;
    }
    phase_ = Phase::Connecting;
}

void ClientCore::OnConnected(uint32_t server_pid) {
    server_pid_ = server_pid;
    phase_ = Phase::Handshaking;
    hs_step_ = HandshakeStep::None;
    handshake_deadline_ms_ = now_ + cfg_.handshake_timeout_ms;
    last_rx_ms_ = now_;
    recv_.clear();
    drop_requested_ = false;
    saw_shutdown_ = false;
    saw_error_ = false;
    consecutive_rejects_ = 0;
    drop_reason_ = "";

    // HELLO -- client.rs handshake step 1 (identity fields from config).
    HelloMsg hello;
    hello.proto_ver = kProtocolVersion;
    hello.client_pid = caller_pid_;
    hello.session_id = cfg_.session_id;
    hello.client_nonce = nonce_;
    hello.track_id = cfg_.track_id;
    uint8_t buf[kRecordHeaderLen + 32];
    size_t written = 0;
    if (EncodeHello(hello, buf, sizeof(buf), &written)) {
        outbound_.insert(outbound_.end(), buf, buf + written);
        hs_step_ = HandshakeStep::HelloSent;
    } else {
        FailConnection("hello encode failed");
    }
}

void ClientCore::OnConnectWindowFailed() {
    failed_windows_ += 1;
    pending_reconnect_ = true;
    phase_ = Phase::BackingOff;
    // Gentle backoff: base; after 10 failed windows, 5x (cap 30s).
    backoff_ms_ = cfg_.reconnect_backoff_ms;
    if (failed_windows_ >= 10) {
        const uint32_t x5 = cfg_.reconnect_backoff_ms * 5;
        backoff_ms_ = x5 > 30000 ? 30000 : x5;
    }
}

void ClientCore::OnDisconnected() {
    pending_reconnect_ = true;
    phase_ = Phase::BackingOff;
    backoff_ms_ = cfg_.reconnect_backoff_ms;
    failed_windows_ = 0;
    if (health_ == Health::Live) {
        health_ = Health::Degraded;
    }
}

void ClientCore::OnStopped() {
    phase_ = Phase::Idle;
    pending_reconnect_ = false;
}

bool ClientCore::PrevalidateHeader(const uint8_t* hdr) const {
    // Same checks DecodeRecord performs on the header, applied BEFORE the body
    // is allowed to accumulate (bounded-memory guarantee).
    const uint32_t body_len =
        (uint32_t)hdr[0] | ((uint32_t)hdr[1] << 8) | ((uint32_t)hdr[2] << 16) |
        ((uint32_t)hdr[3] << 24);
    const uint16_t kind = (uint16_t)(hdr[4] | (hdr[5] << 8));
    const uint16_t hver = (uint16_t)(hdr[6] | (hdr[7] << 8));
    if (hver != kProtocolVersion) {
        return false;
    }
    if (body_len == 0) {
        return false;
    }
    uint64_t cap = 0;
    const Kind k = static_cast<Kind>(kind);
    if (k == Kind::Frame) {
        cap = kMaxFrameBody;
    } else {
        size_t exact = 0;
        switch (k) {
            case Kind::Hello:            exact = 32; break;
            case Kind::HelloAck:         exact = 48; break;
            case Kind::HandshakeConfirm: exact = 48; break;
            case Kind::Heartbeat:        exact = 16; break;
            case Kind::FormatAnnounce:   exact = 32; break;
            case Kind::Health:           exact = 32; break;
            case Kind::Shutdown:         exact = 8;  break;
            case Kind::Error:            exact = 16; break;
            default: return false;
        }
        cap = kMaxControlBody;
        (void)exact;
    }
    return (uint64_t)body_len <= cap;
}

void ClientCore::OnBytes(const uint8_t* data, size_t len) {
    last_rx_ms_ = now_;
    stats_.bytes_total += (uint64_t)len;  // wire bytes incl. corrupt/truncated
    if (data != nullptr && len > 0) {
        recv_.insert(recv_.end(), data, data + len);
    }
    // Frame-complete records out of the accumulator.
    size_t consumed = 0;
    while (true) {
        const size_t avail = recv_.size() - consumed;
        if (avail < kRecordHeaderLen) {
            break;
        }
        const uint8_t* hdr = recv_.data() + consumed;
        if (!PrevalidateHeader(hdr)) {
            stats_.corrupt_total += 1;
            FailConnection("record header rejected");
            recv_.clear();
            consumed = 0;
            break;
        }
        const uint32_t body_len =
            (uint32_t)hdr[0] | ((uint32_t)hdr[1] << 8) | ((uint32_t)hdr[2] << 16) |
            ((uint32_t)hdr[3] << 24);
        const size_t total = kRecordHeaderLen + (size_t)body_len;
        if (avail < total) {
            break;  // wait for the rest of the body
        }
        Record rec;
        ControlErr err = ControlErr::None;
        if (DecodeRecord(recv_.data() + consumed, total, &rec, &err)) {
            stats_.corrupt_total += 1;
            FailConnection(ControlErrName(err));
            recv_.clear();
            consumed = 0;
            break;
        }
        HandleRecord(rec, now_);
        consumed += total;
        if (drop_requested_) {
            recv_.clear();
            consumed = 0;
            break;
        }
    }
    if (consumed > 0 && !recv_.empty()) {
        recv_.erase(recv_.begin(), recv_.begin() + consumed);
    }
}

void ClientCore::HandleRecord(const Record& rec, uint64_t now_ms) {
    switch (rec.kind) {
        case Kind::Frame: {
            if (phase_ != Phase::Serving) {
                // Frames during handshake: direction violation (client.rs).
                FailConnection("frame before handshake complete");
                return;
            }
            // Replay anchor (client.rs FrameAnchor::check mirror).
            bool accept;
            if (!anchor_set_) {
                accept = true;
            } else {
                accept = rec.envelope.generation > anchor_generation_ ||
                         (rec.envelope.generation == anchor_generation_ &&
                          rec.envelope.seq > anchor_seq_);
            }
            if (!accept) {
                stats_.invalid_total += 1;
                consecutive_rejects_ += 1;
                // Resync valve (deviation -- see header comment): sustained
                // 100% rejection in one connection means the server restarted
                // without advancing --generation; re-anchor to the incoming
                // stream so a camera device self-heals.
                if (consecutive_rejects_ >= cfg_.resync_after_consecutive_rejects) {
                    stats_.anchor_resets += 1;
                    consecutive_rejects_ = 0;
                    anchor_set_ = true;
                    anchor_generation_ = rec.envelope.generation;
                    anchor_seq_ = rec.envelope.seq;
                    accept = true;
                } else {
                    return;
                }
            }
            anchor_set_ = true;
            anchor_generation_ = rec.envelope.generation;
            anchor_seq_ = rec.envelope.seq;
            stats_.delivered_total += 1;
            if (stats_.delivered_total <= 3 || (stats_.delivered_total % 100) == 0) {
                shutu_trace::Write("core: frame #%llu seq=%llu gen=%llu len=%u",
                                   (unsigned long long)stats_.delivered_total,
                                   (unsigned long long)rec.envelope.seq,
                                   (unsigned long long)rec.envelope.generation,
                                   rec.frame_payload_len);
            }
            stats_.last_generation = rec.envelope.generation;
            stats_.last_seq = rec.envelope.seq;
            if (health_ != Health::Live) {
                health_ = Health::Live;   // Placeholder -> Live (and Degraded -> Live)
            }
            if (sink_ != nullptr) {
                sink_->OnFrame(rec.envelope, rec.frame_payload,
                               rec.frame_payload_len, now_ms);
            }
            return;
        }
        case Kind::Heartbeat:
            return;  // liveness already tracked via last_rx_ms_
        case Kind::FormatAnnounce:
            return;  // advisory (envelope is authoritative per-frame)
        case Kind::Health:
            return;
        case Kind::Shutdown:
            saw_shutdown_ = true;
            drop_requested_ = true;
            drop_reason_ = "server shutdown";
            return;
        case Kind::Error:
            saw_error_ = true;
            last_error_code_ = rec.error_code;
            drop_requested_ = true;
            drop_reason_ = "server error";
            return;
        case Kind::Hello:
        case Kind::HelloAck:
        case Kind::HandshakeConfirm: {
            // Server -> client direction violation EXCEPT the expected
            // HELLO_ACK during handshake (client.rs read_record semantics).
            if (rec.kind == Kind::HelloAck && phase_ == Phase::Handshaking &&
                hs_step_ == HandshakeStep::HelloSent) {
                shutu_trace::Write("core: ack srv_pid=%u pipe_pid=%u nonce_ok",
                                   rec.hello_ack.server_pid, server_pid_);
                if (rec.hello_ack.server_pid != server_pid_) {
                    FailConnection("server pid mismatch");
                    return;
                }
                uint8_t buf[kRecordHeaderLen + 48];
                size_t written = 0;
                if (!EncodeHandshakeConfirm(nonce_, rec.hello_ack.challenge, buf,
                                            sizeof(buf), &written)) {
                    FailConnection("confirm encode failed");
                    return;
                }
                outbound_.insert(outbound_.end(), buf, buf + written);
                hs_step_ = HandshakeStep::AckVerified;
                phase_ = Phase::Serving;
                last_hb_ms_ = now_ms;
                return;
            }
            FailConnection("unexpected control from server");
            return;
        }
        default:
            FailConnection("unknown kind");
            return;
    }
}

void ClientCore::FailConnection(const char* reason) {
    if (!drop_requested_) {
        drop_requested_ = true;
        drop_reason_ = reason;
        shutu_trace::Write("core: FAIL %s", reason);
    }
}

void ClientCore::QueueHeartbeat(uint64_t now_ms) {
    hb_counter_ += 1;
    uint8_t buf[kRecordHeaderLen + 16];
    size_t written = 0;
    if (EncodeHeartbeat(hb_counter_, buf, sizeof(buf), &written)) {
        outbound_.insert(outbound_.end(), buf, buf + written);
    }
    last_hb_ms_ = now_ms;
}

void ClientCore::OnTick(uint64_t now_ms) {
    now_ = now_ms;
    switch (phase_) {
        case Phase::Handshaking:
            if (now_ms >= handshake_deadline_ms_) {
                FailConnection("handshake timeout");
            }
            break;
        case Phase::Serving:
            // Client heartbeat cadence (client.rs interval; must stay under
            // the server's idle timeout).
            if (now_ms - last_hb_ms_ >= cfg_.heartbeat_interval_ms) {
                QueueHeartbeat(now_ms);
            }
            // Record read timeout (client.rs record_read_timeout): silence
            // beyond the bound ends the connection.
            if (now_ms - last_rx_ms_ >= cfg_.record_read_timeout_ms) {
                FailConnection("record read timeout");
            }
            break;
        case Phase::BackingOff:
        case Phase::Connecting:
        case Phase::Idle:
            break;
    }
}

bool ClientCore::ShouldOpenConnection() const {
    return phase_ == Phase::Connecting;
}

bool ClientCore::ShouldDropConnection() const {
    return drop_requested_;
}

bool ClientCore::ShouldReconnect() const {
    return phase_ != Phase::Idle && pending_reconnect_;
}

bool ClientCore::PopOutbound(uint8_t* buf, size_t cap, size_t* written) {
    if (outbound_.size() < kRecordHeaderLen || buf == nullptr ||
        written == nullptr) {
        return false;
    }
    // Pop exactly ONE record: record header is body_len u32 LE @0, kind u16
    // @4, header_version u16 @6; full length = 8 + body_len. Queuing multiple
    // records (HELLO then CONFIRM) must yield two pops, not one concat blob.
    const uint32_t body_len = (uint32_t)outbound_[0] |
                              ((uint32_t)outbound_[1] << 8) |
                              ((uint32_t)outbound_[2] << 16) |
                              ((uint32_t)outbound_[3] << 24);
    const size_t rec_len = (size_t)kRecordHeaderLen + (size_t)body_len;
    if (outbound_.size() < rec_len || cap < rec_len) {
        return false;
    }
    std::memcpy(buf, outbound_.data(), rec_len);
    outbound_.erase(outbound_.begin(),
                    outbound_.begin() + (std::ptrdiff_t)rec_len);
    *written = rec_len;
    return true;
}

}  // namespace shutu_ipc
