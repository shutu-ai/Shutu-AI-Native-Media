// ClientCore -- pure connection state machine (M1-T5).
//
// Behavior mirror of runtime/device-bridge/src/client.rs (connect -> S3
// identity verify -> handshake -> receive loop -> reconnect with preserved
// anchor/stats), split from I/O so the degradation state machine is unit-
// testable without Win32 pipes (task field 6: degradation state machine as pure C++ tests).
//
// The I/O shell (pipe_client.cpp) drives: pipe open/retry, image-name
// verification (before OnConnected), byte pumps, and outbound writes.
// This core owns: framing, handshake sequencing, heartbeat cadence,
// record timeouts, replay anchor, resync valve, reconnect backoff, health.
//
// Deviations from the one-shot Rust client (documented in DIFF_NOTES.md):
//   - Resident client: SHUTDOWN / ERROR / timeout end the *connection* and
//     schedule reconnect (Rust run() returns; a camera device must recover).
//   - Resync valve: N consecutive anchor rejects in one connection reset the
//     anchor to the incoming (generation, seq) -- self-heal for a restarted
//     server that did not advance --generation (counted as anchor_resets).

#ifndef SHUTU_CLIENT_CORE_H
#define SHUTU_CLIENT_CORE_H

#include "shutu_ipc.h"

#include <vector>

namespace shutu_ipc {

// Frame acceptor (stage publisher). Called only from OnBytes processing --
// i.e., on the client thread, never concurrently with itself.
class FrameSink {
public:
    virtual ~FrameSink() {}
    virtual void OnFrame(const DecodedEnvelope& env, const uint8_t* payload,
                         uint32_t len, uint64_t now_ms) = 0;
};

class ClientCore {
public:
    explicit ClientCore(const ClientConfig& cfg);

    void SetSink(FrameSink* sink);          // may be nullptr (stats-only use)
    void SetRandomNonce(uint64_t nonce);    // fresh per connect attempt
    void SetCallerPid(uint32_t pid);        // real PID; before OnConnected

    // ---- shell events ----
    void OnConnecting();                    // connect window begins
    void OnConnected(uint32_t server_pid);  // pipe open + identity verified
    void OnConnectWindowFailed();           // retries exhausted / identity reject
    void OnDisconnected();                  // pipe closed (any cause)
    void OnStopped();                       // terminal stop (Idle; no reconnect)
    void OnBytes(const uint8_t* data, size_t len);
    void OnTick(uint64_t now_ms);           // drives all timers

    // ---- shell queries ----
    bool ShouldOpenConnection() const;      // shell may attempt a connect window
    bool ShouldDropConnection() const;      // end current serve loop
    bool ShouldReconnect() const;           // after drop: schedule another window
    bool PopOutbound(uint8_t* buf, size_t cap, size_t* written);
    uint32_t current_backoff_ms() const { return backoff_ms_; }
    Phase phase() const { return phase_; }
    Health health() const { return health_; }
    const ClientStats& stats() const { return stats_; }
    const char* drop_reason() const { return drop_reason_; }
    uint32_t last_server_error_code() const { return last_error_code_; }

private:
    enum class HandshakeStep : int {
        None = 0,
        HelloSent,
        AckVerified,
    };

    void HandleRecord(const Record& rec, uint64_t now_ms);
    void FailConnection(const char* reason);     // protocol violation / timeout
    void QueueHeartbeat(uint64_t now_ms);
    bool PrevalidateHeader(const uint8_t* hdr) const;

    ClientConfig cfg_;
    FrameSink* sink_ = nullptr;
    uint64_t nonce_ = 0;
    uint32_t caller_pid_ = 1;

    Phase phase_ = Phase::Idle;
    HandshakeStep hs_step_ = HandshakeStep::None;
    uint32_t server_pid_ = 0;

    // Timers (ms, monotonic; shell supplies now_ms).
    uint64_t now_ = 0;
    uint64_t handshake_deadline_ms_ = 0;
    uint64_t last_rx_ms_ = 0;
    uint64_t last_hb_ms_ = 0;

    // Framing accumulator (bounded: caps pre-validated before accumulation).
    std::vector<uint8_t> recv_;

    // Outbound queue (HELLO / CONFIRM / HEARTBEAT; small fixed reserve).
    std::vector<uint8_t> outbound_;
    uint64_t hb_counter_ = 0;

    // Drop / lifecycle flags.
    bool drop_requested_ = false;
    bool saw_shutdown_ = false;
    bool saw_error_ = false;
    bool pending_reconnect_ = false;
    uint32_t failed_windows_ = 0;
    uint32_t backoff_ms_ = 0;
    const char* drop_reason_ = "";
    uint32_t last_error_code_ = 0;

    // Replay anchor + resync valve (anchor persists across reconnects).
    bool anchor_set_ = false;
    uint64_t anchor_generation_ = 0;
    uint64_t anchor_seq_ = 0;
    uint64_t consecutive_rejects_ = 0;

    Health health_ = Health::Placeholder;
    ClientStats stats_ = {};  // explicit zero-init (POD; ctor never touches it)
};

}  // namespace shutu_ipc

#endif  // SHUTU_CLIENT_CORE_H
