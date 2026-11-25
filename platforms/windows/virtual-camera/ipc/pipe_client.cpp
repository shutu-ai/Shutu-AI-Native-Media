// IpcFrameInput implementation (M1-T5) -- see pipe_client.h.

// _CRT_RAND_S must be defined before the FIRST inclusion of <stdlib.h>
// (direct or via windows.h) for rand_s to be declared.
#define _CRT_RAND_S

#include "pipe_client.h"

#include "pipe_wait.h"
#include "shutu_trace.h"

#include <process.h>
#include <stdlib.h>   // rand_s (OS CSPRNG; needs _CRT_RAND_S above)
#include <wchar.h>

#include <algorithm>

namespace shutu_ipc {

namespace {

uint64_t NowMs() {
    return GetTickCount64();
}

// Serve-loop idle cadence when no data is waiting: timers (heartbeat, timeouts) are
// ticked about every 10 ms, while data wakes the loop immediately (pipe_wait.h).
constexpr uint32_t kIdlePollMs = 10;

}  // namespace

IpcFrameInput::IpcFrameInput(const ClientConfig& cfg) : cfg_(cfg), core_(cfg) {
    core_.SetSink(this);
}

IpcFrameInput::~IpcFrameInput() {
    Stop();
}

void IpcFrameInput::OnFrame(const DecodedEnvelope& env, const uint8_t* payload,
                            uint32_t len, uint64_t now_ms) {
    stage_.Publish(env, payload, len, now_ms);
}

bool IpcFrameInput::Start() {
    if (thread_ != nullptr) {
        return false;
    }
    stop_flag_ = 0;
    const uintptr_t handle = _beginthreadex(nullptr, 0, ThreadMain, this, 0, nullptr);
    thread_ = (handle == 0) ? nullptr : (HANDLE)handle;
    return thread_ != nullptr;
}

void IpcFrameInput::Stop() {
    if (thread_ == nullptr) {
        return;
    }
    InterlockedExchange(&stop_flag_, 1);
    // Poll loop checks stop_flag_ every <= 50ms; join with generous margin.
    const DWORD wait = WaitForSingleObject(thread_, 15000);
    if (wait == WAIT_TIMEOUT) {
        // Diagnostics path: never leak the thread silently. The thread only
        // blocks on Sleep() and synchronous pipe reads bounded by the poll
        // design; 15s exhaustion indicates a defect, not a normal stop.
        CloseHandle(thread_);
        thread_ = nullptr;
        return;
    }
    CloseHandle(thread_);
    thread_ = nullptr;
}

StageCopy IpcFrameInput::TryCopyLatest(uint8_t* dest, LONG pitch, size_t dest_len,
                                       uint16_t want_format, uint32_t width,
                                       uint32_t height, bool* is_new,
                                       DecodedEnvelope* env_out) {
    const uint64_t t0 = QpcNs();
    const StageCopy rc =
        stage_.TryCopyLatest(dest, pitch, dest_len, want_format, width, height,
                             &last_copied_epoch_, is_new, env_out, NowMs());
    // Ring only SUCCESSFUL copies: Empty/mismatch paths are ~zero-cost and
    // would drag the percentiles away from the frame-delivery span of interest.
    if (rc == StageCopy::Ok) {
        copy_ring_.Record(QpcNs() - t0);
    }
    return rc;
}

void IpcFrameInput::NsRing::Record(uint64_t ns) {
    std::lock_guard<std::mutex> lock(m);
    slots[pos] = ns;
    pos = (pos + 1) % kCapacity;
    if (len < kCapacity) {
        len += 1;
    }
}

PerfSnapshot IpcFrameInput::NsRing::Snapshot() const {
    uint64_t sorted[kCapacity];
    size_t n = 0;
    {
        std::lock_guard<std::mutex> lock(m);
        n = len;
        for (size_t i = 0; i < n; ++i) {
            sorted[i] = slots[i];
        }
    }
    std::sort(sorted, sorted + n);
    return MakePerfSnapshot(sorted, n);
}

PerfSnapshot IpcFrameInput::copy_perf() const {
    return copy_ring_.Snapshot();
}

Health IpcFrameInput::health() const {
    return core_.health();
}

ClientStats IpcFrameInput::stats() const {
    ClientStats s = core_.stats();
    s.placeholders_served = (uint64_t)placeholders_served_;
    s.redelivered = (uint64_t)redelivered_;
    s.budget_violations = (uint64_t)budget_violations_;
    s.identity_checks_denied = (uint64_t)identity_checks_denied_;
    return s;
}

unsigned __stdcall IpcFrameInput::ThreadMain(void* arg) {
    static_cast<IpcFrameInput*>(arg)->Run();
    return 0;
}

bool IpcFrameInput::TryOpenPipe(HANDLE* out_handle, uint32_t* out_server_pid) {
    *out_handle = INVALID_HANDLE_VALUE;
    HANDLE h = CreateFileW(cfg_.pipe_full_name, GENERIC_READ | GENERIC_WRITE,
                           0, nullptr, OPEN_EXISTING, 0, nullptr);
    if (h == INVALID_HANDLE_VALUE) {
        const DWORD err = GetLastError();
        shutu_trace::Write("open: CreateFileW fail err=%lu", err);
        if (err == ERROR_FILE_NOT_FOUND || err == ERROR_PIPE_BUSY) {
            return false;  // retry window (client.rs open_with_retry semantics)
        }
        return false;      // other errors also loop via backoff (resident client)
    }
    // S3-1: server identity -- PID + image name, BEFORE any app-layer byte.
    ULONG pid = 0;
    if (!GetNamedPipeServerProcessId(h, &pid) || pid == 0) {
        shutu_trace::Write("open: GetNamedPipeServerProcessId fail err=%lu",
                           GetLastError());
        CloseHandle(h);
        return false;
    }
    if (cfg_.server_image_name != nullptr && cfg_.server_image_name[0] != 0) {
        HANDLE proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if (proc == nullptr) {
            const DWORD open_err = GetLastError();
            shutu_trace::Write("open: OpenProcess fail err=%lu", open_err);
            if (open_err == ERROR_ACCESS_DENIED) {
                // S3-1 refinement (real-machine finding 2026-11-15): cross-token
                // topology. The client runs inside Frame Server (LocalService)
                // while the pipe server runs under a different account (user
                // session in dev; a distinct service account is possible in
                // production). Windows denies PROCESS_QUERY_LIMITED_INFORMATION
                // across accounts BY DESIGN, so the image check is unenforceable
                // there. Fail OPEN, counted: channel protection falls to the
                // server-side pipe DACL (deployment config, ADR-012 S2: D:P +
                // client-SID grant) plus the app-layer handshake. Same-session
                // impostors -- the threat this check exists for -- are NOT
                // affected: their OpenProcess succeeds and the image compare
                // below stays fail-closed.
                InterlockedIncrement64(&identity_checks_denied_);
                shutu_trace::Write("open: OK fail-open pid=%lu", (unsigned long)pid);
                *out_handle = h;
                *out_server_pid = pid;
                return true;
            }
            CloseHandle(h);
            return false;  // fail-closed: cannot verify => do not talk
        }
        WCHAR image[MAX_PATH * 2];
        DWORD size = (DWORD)(sizeof(image) / sizeof(image[0]));
        BOOL ok = QueryFullProcessImageNameW(proc, 0, image, &size);
        CloseHandle(proc);
        if (!ok) {
            CloseHandle(h);
            return false;
        }
        const WCHAR* slash = std::wcsrchr(image, L'\\');
        const WCHAR* base = slash != nullptr ? slash + 1 : image;
        if (_wcsicmp(base, cfg_.server_image_name) != 0) {
            shutu_trace::Write("open: image mismatch => impostor reject");
            CloseHandle(h);
            return false;  // impostor => never send HELLO
        }
    }
    shutu_trace::Write("open: OK verified pid=%lu", (unsigned long)pid);
    *out_handle = h;
    *out_server_pid = pid;
    return true;
}

void IpcFrameInput::Run() {
    uint8_t io[kRecordHeaderLen + 64];
    size_t written = 0;
    DWORD got = 0;
    uint8_t pipe_buf[65536];

    while (!stop_flag_) {
        // OS CSPRNG (stdlib.h rand_s yields 32 bits per call; compose two).
        uint32_t nonce_lo = 0;
        uint32_t nonce_hi = 0;
        (void)rand_s(&nonce_lo);
        (void)rand_s(&nonce_hi);
        const uint64_t nonce =
            ((uint64_t)nonce_hi << 32) | (uint64_t)nonce_lo;

        core_.SetRandomNonce(nonce);
        core_.SetCallerPid((uint32_t)GetCurrentProcessId());
        core_.OnConnecting();

        // Connect window: connect_retry_count attempts, retry_interval apart.
        HANDLE pipe = INVALID_HANDLE_VALUE;
        uint32_t server_pid = 0;
        bool opened = false;
        for (uint32_t i = 0; i < cfg_.connect_retry_count && !stop_flag_; ++i) {
            if (TryOpenPipe(&pipe, &server_pid)) {
                opened = true;
                break;
            }
            Sleep(cfg_.connect_retry_interval_ms);
        }
        if (stop_flag_) {
            break;
        }
        if (!opened) {
            core_.OnConnectWindowFailed();
            // Wait out the backoff in small slices so Stop() stays bounded.
            const uint32_t backoff = core_.current_backoff_ms();
            for (uint32_t waited = 0; waited < backoff && !stop_flag_; waited += 25) {
                Sleep(25);
            }
            continue;
        }

        // Time-domain anchor (real-machine fix 2026-11-15, salvaged trace
        // G1-20261115-151457-d414/trace-salvage-pre.txt): OnConnected derives
        // handshake_deadline_ms_ from the now_ member, which no prior OnTick
        // has set on the FIRST connection (0) -- the deadline lands in a
        // garbage domain and OnTick insta-fails "handshake timeout" ~5ms in.
        // Same stale-now_ poisons last_rx_ms_. Feeding one tick here keeps
        // ClientCore's contract (time enters only via OnTick) and makes the
        // first connection live. Harness impact before the fix: S1/S2 showed
        // a phantom first reconnect (reconnects=1 / delivered_at_first_
        // reconnect=0); on the real machine every 300-sample stream window
        // burned its whole connect budget on this cycle.
        core_.OnTick(NowMs());
        core_.OnConnected(server_pid);
        shutu_trace::Write("run: connected pid=%u", server_pid);

        // Serve loop: pump bytes + timers + outbound writes.
        bool io_dead = false;
        while (!stop_flag_ && !io_dead) {
            DWORD avail = 0;
            if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &avail, nullptr)) {
                shutu_trace::Write("run: PeekNamedPipe fail err=%lu", GetLastError());
                io_dead = true;
                break;
            }
            while (avail > 0) {
                const DWORD want =
                    avail > (DWORD)sizeof(pipe_buf) ? (DWORD)sizeof(pipe_buf) : avail;
                if (!ReadFile(pipe, pipe_buf, want, &got, nullptr) || got == 0) {
                    shutu_trace::Write("run: ReadFile fail err=%lu", GetLastError());
                    io_dead = true;
                    break;
                }
                core_.OnBytes(pipe_buf, got);
                if (core_.ShouldDropConnection()) {
                    break;
                }
                if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &avail, nullptr)) {
                    shutu_trace::Write("run: PeekNamedPipe2 fail err=%lu", GetLastError());
                    io_dead = true;
                    break;
                }
            }
            if (stop_flag_ || io_dead || core_.ShouldDropConnection()) {
                if (core_.ShouldDropConnection()) {
                    shutu_trace::Write("run: drop reason=%s", core_.drop_reason());
                }
                break;
            }
            core_.OnTick(NowMs());
            // Outbound writes (HELLO / CONFIRM / HEARTBEAT).
            while (core_.PopOutbound(io, sizeof(io), &written)) {
                const unsigned kind =
                    (unsigned)(io[4] | ((unsigned)io[5] << 8));
                DWORD sent = 0;
                if (!WriteFile(pipe, io, (DWORD)written, &sent, nullptr) ||
                    sent != (DWORD)written) {
                    shutu_trace::Write("run: WriteFile kind=0x%04x len=%zu fail err=%lu",
                                       kind, written, GetLastError());
                    io_dead = true;
                    break;
                }
                shutu_trace::Write("run: tx kind=0x%04x len=%zu", kind, written);
            }
            if (stop_flag_ || io_dead || core_.ShouldDropConnection()) {
                if (core_.ShouldDropConnection()) {
                    shutu_trace::Write("run: drop2 reason=%s", core_.drop_reason());
                }
                break;
            }
            // Stop() must stay bounded AND a frame must not wait for a whole timer tick.
            // M1-T6 P2-2 (see pipe_wait.h): the previous unconditional 10 x Sleep(1) was a
            // 156.25 ms poll period inside the Frame Server (Sleep(1) = one 15.625 ms tick
            // there), so frames reached MF in batches with a 0..156 ms handoff. Now: return
            // as soon as bytes arrive, otherwise tick about every 10 ms.
            (void)WaitForPipeData(pipe, &stop_flag_, kIdlePollMs);
        }
        shutu_trace::Write("run: serve loop exit stop=%d dead=%d drop=%s",
                           (int)stop_flag_, (int)io_dead, core_.drop_reason());

        CloseHandle(pipe);
        pipe = INVALID_HANDLE_VALUE;
        if (stop_flag_) {
            break;
        }
        // Pipe died or protocol drop: either way schedule reconnect.
        core_.OnDisconnected();
        shutu_trace::Write("run: disconnected recon=%u corrupt=%llu",
                           core_.stats().reconnects,
                           (unsigned long long)core_.stats().corrupt_total);
        // Backoff before the next window (bounded slices for prompt Stop()).
        const uint32_t backoff = core_.current_backoff_ms();
        for (uint32_t waited = 0; waited < backoff && !stop_flag_; waited += 25) {
            Sleep(25);
        }
    }
    core_.OnStopped();
}

bool NormalizePipeName(const wchar_t* name, wchar_t* out, size_t out_cap) {
    if (name == nullptr || name[0] == 0 || out == nullptr || out_cap < 9 + 1) {
        return false;
    }
    static const wchar_t kFull[] = L"\\\\.\\pipe\\";
    const size_t full_len = 9;  // chars in kFull
    // Folded form "\.\pipe\" (MSYS collapses leading backslashes).
    if (wcsncmp(name, L"\\.\\pipe\\", 8) == 0) {
        if (out_cap < full_len + wcslen(name + 8) + 1) {
            return false;
        }
        wcscpy_s(out, out_cap, kFull);
        wcscat_s(out, out_cap, name + 8);
        return true;
    }
    if (wcsncmp(name, kFull, full_len) == 0) {
        if (out_cap < wcslen(name) + 1) {
            return false;
        }
        wcscpy_s(out, out_cap, name);
        return true;
    }
    if (out_cap < full_len + wcslen(name) + 1) {
        return false;
    }
    wcscpy_s(out, out_cap, kFull);
    wcscat_s(out, out_cap, name);
    return true;
}

}  // namespace shutu_ipc
