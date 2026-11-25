// PipeWait -- data-responsive waiting for the IPC client thread (M1-T6, P2-2).
//
// Why this exists (real-machine finding 2026-11-24, run G1-20261116-155907-4428): the
// client's serve loop ended every iteration with an unconditional `for (10) Sleep(1)`.
// Outside a process that requests a finer timer resolution a Sleep(1) is one 15.625 ms tick
// (measured directly: 30 x Sleep(1) took 469 ms in a plain test process), so the loop was a
// 156.25 ms poll period inside the Frame Server: frames reached MF in batches and the
// producer->MF handoff was 0..156 ms before any producer queueing. Evidence: the DLL's
// every-100-frames markers are spaced exact multiples of 156.25 ms (k = 21/22), the handoff
// was p50 58 ms / p95 142 ms, while a direct asynchronous pipe client sees 5-7 ms.
//
// Contract:
//   - WaitForPipeData() returns as soon as the pipe has bytes to read, when the caller asks
//     to stop, or after about `max_wait_ms` of silence -- whichever comes first;
//   - the sleep quantum is ~1 ms regardless of the system timer resolution (a high-resolution
//     waitable timer, Windows 10 1803+; it does not change the system-wide resolution). If
//     that timer cannot be created, Sleep(1) slices are used: still correct, just slower to
//     wake on systems with a coarse tick;
//   - no overlapped I/O and no CancelIo: nothing here can leave a pending operation behind,
//     so Stop() stays bounded by construction (P1-2 discipline).

#ifndef SHUTU_PIPE_WAIT_H
#define SHUTU_PIPE_WAIT_H

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

#include <cstdint>

namespace shutu_ipc {

namespace pipe_wait_detail {

/// CREATE_WAITABLE_TIMER_HIGH_RESOLUTION (not in older SDK headers; Windows 10 1803+).
constexpr ULONG kHighResolutionTimer = 0x00000002;

/// Monotonic nanoseconds from the performance counter.
inline uint64_t NowNs() noexcept {
    LARGE_INTEGER f{}, c{};
    // The frequency is constant after boot; QueryPerformanceCounter itself is cheap.
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    if (f.QuadPart <= 0) {
        return 0;
    }
    return (static_cast<uint64_t>(c.QuadPart) * 1000000000ULL) /
           static_cast<uint64_t>(f.QuadPart);
}

}  // namespace pipe_wait_detail

/// One-millisecond-ish sleeper. Not internally synchronized: one per thread.
class FineTimer {
public:
    FineTimer() noexcept {
        HANDLE h = CreateWaitableTimerExW(nullptr, nullptr, pipe_wait_detail::kHighResolutionTimer,
                                           TIMER_ALL_ACCESS);
        if (h != nullptr) {
            high_res_ = true;
        } else {
            // Fallback: an ordinary (tick-granular) waitable timer. Auto-reset like the
            // high-resolution one, so the sleep path below is the same for both.
            h = CreateWaitableTimerW(nullptr, FALSE, nullptr);
        }
        timer_ = h;
    }
    ~FineTimer() noexcept {
        if (timer_ != nullptr) {
            CloseHandle(timer_);
        }
    }
    FineTimer(const FineTimer&) = delete;
    FineTimer& operator=(const FineTimer&) = delete;

    /// True when the high-resolution waitable timer is in use.
    bool precise() const noexcept { return high_res_; }

    /// Sleeps about `ms` milliseconds (`ms` >= 1).
    void Sleep(uint32_t ms) const noexcept {
        LARGE_INTEGER due{};
        due.QuadPart = -(static_cast<LONGLONG>(ms)) * 10000;  // relative, 100 ns units
        if (timer_ != nullptr &&
            SetWaitableTimer(timer_, &due, 0, nullptr, nullptr, 0) != 0) {
            // The timer is auto-reset and re-armed on every call, so a stale signal from a
            // previous sleep cannot shorten this one. The cap only guards against a timer
            // that never fires (never observed): then we return late, never early.
            (void)WaitForSingleObject(timer_, ms + 100);
            return;
        }
        ::Sleep(ms);
    }

private:
    HANDLE timer_ = nullptr;
    bool high_res_ = false;
};

/// Outcome of WaitForPipeData.
enum class PipeWait {
    Data = 0,     // the pipe has bytes to read
    Timeout = 1,  // no data within the wait budget (or the handle is not usable)
    Stop = 2,     // the stop flag was raised
};

/// Waits until `pipe` has bytes to read, `*stop_flag` becomes non-zero, or about
/// `max_wait_ms` have elapsed -- whichever comes first. Looks for data BEFORE every ~1 ms
/// sleep slice, so a frame that arrives mid-wait is picked up within about a millisecond.
/// An unusable handle returns Timeout at once (the caller's read path reports the error).
inline PipeWait WaitForPipeData(HANDLE pipe, const volatile LONG* stop_flag,
                                uint32_t max_wait_ms) noexcept {
    // One timer per thread; created on first use, closed at thread exit.
    static thread_local FineTimer timer;
    const uint64_t start = pipe_wait_detail::NowNs();
    const uint64_t budgetNs = static_cast<uint64_t>(max_wait_ms) * 1000000ULL;
    for (;;) {
        if (*stop_flag != 0) {
            return PipeWait::Stop;
        }
        DWORD avail = 0;
        if (PeekNamedPipe(pipe, nullptr, 0, nullptr, &avail, nullptr) == 0) {
            return PipeWait::Timeout;
        }
        if (avail > 0) {
            return PipeWait::Data;
        }
        if (pipe_wait_detail::NowNs() - start >= budgetNs) {
            return PipeWait::Timeout;
        }
        timer.Sleep(1);
    }
}

}  // namespace shutu_ipc

#endif  // SHUTU_PIPE_WAIT_H
