// IpcFrameInput -- Win32 pipe-client shell + MF-facing frame source (M1-T5).
//
// Owns the client thread (connect window / S3 identity verify / serve loop /
// reconnect), the FrameStage published by ClientCore, and the counters the
// media path reads. The MF RequestSample callback uses ONLY:
//   - TryCopyLatest(): stage mutex (held <= one memcpy) + arithmetic -- no
//     pipe/event/sleep waits, hard budget enforced by the caller.
//   - health()/stats(): atomics-free snapshots via short mutex hold.
//
// I/O discipline (P1-2 lesson, ADR-012 S5): synchronous pipe handles +
// PeekNamedPipe polling with bounded sleeps on the CLIENT THREAD only.
// Zero overlapped I/O, zero CancelIo -- shutdown = stop flag + join.

#ifndef SHUTU_PIPE_CLIENT_H
#define SHUTU_PIPE_CLIENT_H

#include <windows.h>

#include <cstddef>
#include <mutex>

#include "client_core.h"
#include "frame_stage.h"

namespace shutu_ipc {

class IpcFrameInput : private FrameSink {
public:
    explicit IpcFrameInput(const ClientConfig& cfg);
    ~IpcFrameInput() override;

    IpcFrameInput(const IpcFrameInput&) = delete;
    IpcFrameInput& operator=(const IpcFrameInput&) = delete;

    // Spawn the client thread. Returns false if already running.
    bool Start();
    // Signal stop and join the thread (bounded: poll loop wakes <= 50ms).
    void Stop();

    // MF callback path (see frame_stage.h for wait-bounding rationale).
    StageCopy TryCopyLatest(uint8_t* dest, LONG pitch, size_t dest_len,
                            uint16_t want_format, uint32_t width, uint32_t height,
                            bool* is_new, DecodedEnvelope* env_out);

    Health health() const;
    ClientStats stats() const;
    // M1-T6 (goal sec 6): percentile snapshot over the last kPerfRing SUCCESSFUL
    // stage copies (ns spans, callback-side view). Cumulative across reconnects;
    // read any time (short mutex hold) or after Stop().
    PerfSnapshot copy_perf() const;
    // M1-T6 (goal sec 6): whole-RequestSample span ring -- entry -> return,
    // including the stream-lock wait, placeholder serves and the event queue.
    // The callback budget is judged on THIS span (the copy-only view above
    // stayed inside budget while placeholder callbacks ran at 15-33 ms).
    // Written by the MF callback thread; read any time or after Stop().
    void RecordReqNs(uint64_t ns) { req_ring_.Record(ns); }
    PerfSnapshot req_perf() const { return req_ring_.Snapshot(); }
    // M1-T6: wait/copy/publish split from the stage slot (totals + maxes).
    StagePerf stage_perf() const { return stage_.perf(); }
    const wchar_t* pipe_name() const { return cfg_.pipe_full_name; }

    // Media-path accounting (called from RequestSample on the MF thread).
    void CountPlaceholder() { InterlockedIncrement64(&placeholders_served_); }
    void CountRedelivery() { InterlockedIncrement64(&redelivered_); }
    void CountBudgetViolation() { InterlockedIncrement64(&budget_violations_); }
    int64_t placeholders_served() const { return placeholders_served_; }
    int64_t redelivered() const { return redelivered_; }
    int64_t budget_violations() const { return budget_violations_; }

private:
    // M1-T6 perf ring: the last kCapacity ns spans (nearest-rank percentiles).
    // The dedicated mutex is held for one slot store / one read-out
    // (microseconds, bounded -- same discipline as the stage slot).
    struct NsRing {
        void Record(uint64_t ns);
        PerfSnapshot Snapshot() const;
        static constexpr size_t kCapacity = 1024;
        mutable std::mutex m;
        uint64_t slots[kCapacity] = {};
        size_t pos = 0;  // next write slot (wraps)
        size_t len = 0;  // valid samples (caps at kCapacity)
    };
    // Successful TryCopyLatest spans (callback-side view).
    NsRing copy_ring_;
    // Whole RequestSample spans.
    NsRing req_ring_;

    void OnFrame(const DecodedEnvelope& env, const uint8_t* payload,
                 uint32_t len, uint64_t now_ms) override;
    static unsigned __stdcall ThreadMain(void* arg);
    void Run();
    // One connect attempt (single CreateFile; retry window handled by loop).
    // On success fills server_pid (S3-1 identity verify: GetNamedPipeServer-
    // ProcessId + image-name check BEFORE any application-layer bytes).
    bool TryOpenPipe(HANDLE* out_handle, uint32_t* out_server_pid);

    ClientConfig cfg_;
    ClientCore core_;
    FrameStage stage_;

    HANDLE thread_ = nullptr;
    volatile LONG stop_flag_ = 0;
    uint64_t last_copied_epoch_ = 0;   // callback-thread-owned

    volatile LONG64 placeholders_served_ = 0;
    volatile LONG64 redelivered_ = 0;
    volatile LONG64 budget_violations_ = 0;
    // S3-1 fail-open telemetry: OpenProcess denied across token boundaries.
    volatile LONG64 identity_checks_denied_ = 0;
};

// Pipe full-name normalization (client.rs full_pipe_name mirror): accept bare
// name, full name, or MSYS-folded name; always return L"\\.\pipe\<name>".
// Returns false if `name` is empty.
bool NormalizePipeName(const wchar_t* name, wchar_t* out, size_t out_cap);

}  // namespace shutu_ipc

#endif  // SHUTU_PIPE_CLIENT_H
