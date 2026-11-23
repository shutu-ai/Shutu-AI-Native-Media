// shutu_trace.h -- minimal append-only trace for cross-token diagnosis (M1-T5).
//
// Real-machine finding: same-binary pair works same-session (S1/S2) but the
// Frame Server (LocalService) client ghost-closes right after HANDSHAKE_CONFIRM.
// This tracer logs client-side state transitions to a LocalService-writable
// fixed path so one real-machine run pinpoints the drop. Writes happen ONLY at
// state transitions (never per frame), so the COM-callback budget is untouched.
//
// Hardened (2026-11-15, attempt-8 finding: zero files appeared even though the
// traced code provably ran -- a connection was observed server-side):
// - create the target directory explicitly before fopen (errno from fopen_s
//   is otherwise invisible);
// - fall back to C:\ProgramData\Shutu (Authenticated Users can create dirs
//   there) when the service-profile path cannot be opened;
// - mirror every line to OutputDebugStringA (free, no filesystem dependency).
// Open failure = silently disabled (diagnostics must never break the client).
//
// M1-T6 conditioning (goal sec 8): trace is OFF BY DEFAULT. Normal runs write
// nothing (no files, no debug output) -- verified by the trace-off test and by
// the real-machine run. Enabled = EITHER:
//   - environment variable SHUTU_VCAM_TRACE=1 (developer path; user-session
//     processes only -- svchost-hosted Frame Server cannot see user env vars), OR
//   - marker file C:\ProgramData\Shutu\trace.enabled (operator path; any
//     account can be granted read on it; create BEFORE starting the traced
//     process -- the probe result is cached per process at first use via
//     InitOnceExecuteOnce, so removing the marker does not stop an already
//     running instance until it restarts).
// IsEnabled() exists for code that wants to skip building trace-only payloads.

#ifndef SHUTU_TRACE_H
#define SHUTU_TRACE_H

#include <stdarg.h>
#include <stdio.h>
#include <windows.h>

namespace shutu_trace {

// Uncached probe (test seam; IsEnabled caches this once per process).
inline BOOL ProbeNow() {
    char buf[8] = {};
    const DWORD n =
        GetEnvironmentVariableA("SHUTU_VCAM_TRACE", buf, sizeof(buf));
    if (n > 0 && n < sizeof(buf) && buf[0] == '1') {
        return TRUE;
    }
    const DWORD attr =
        GetFileAttributesA("C:\\ProgramData\\Shutu\\trace.enabled");
    return (attr != INVALID_FILE_ATTRIBUTES) ? TRUE : FALSE;
}

// Cached process-lifetime trace gate. Cheap after first call.
//
// 2026-11-23 real-machine finding (run G1-20261116-155907-4428, dump
// svchost.exe.8872.dmp): the previous INIT_ONCE/InitOnceExecuteOnce gate
// fast-failed svchost_FrameServer with 0xC00000F1 -- ntdll aborts when it
// sees the INIT_ONCE in an orphaned in-progress state (value 1, no executing
// claimant), killing the camera host and surfacing to apps as
// 0x800706BE / 0xA00F4241. Reproduced 4x. A diagnostics facility must never
// be able to kill the media host, and this gate runs even when tracing is
// OFF. The interlocked-integer state machine below has no OS state to
// corrupt: worst case under a stray write is a wrong boolean, never process
// death. States: 0=unknown, 1=probing, 2=done(off), 3=done(on).
inline BOOL IsEnabled() {
    static volatile LONG s_state = 0;
    LONG st = InterlockedCompareExchange(&s_state, 0, 0);
    if (st >= 2) {
        return st == 3 ? TRUE : FALSE;
    }
    if (InterlockedCompareExchange(&s_state, 1, 0) == 0) {
        const BOOL on = ProbeNow();
        InterlockedExchange(&s_state, on ? 3 : 2);
        return on;
    }
    // Another thread is probing; the probe is microseconds. Spin briefly,
    // then fall back to an uncached probe (benign duplicate cost only).
    for (int i = 0; i < 2000; ++i) {
        st = InterlockedCompareExchange(&s_state, 0, 0);
        if (st >= 2) {
            return st == 3 ? TRUE : FALSE;
        }
        YieldProcessor();
    }
    return ProbeNow();
}

inline void EmitLine(const char* line) {
    OutputDebugStringA(line);
    OutputDebugStringA("\n");
    static const char* kDirs[] = {
        "C:\\Windows\\ServiceProfiles\\LocalService\\AppData\\Local\\Temp",
        "C:\\ProgramData\\Shutu",
    };
    for (const char* dir : kDirs) {
        (void)CreateDirectoryA(dir, nullptr);  // ERROR_ALREADY_EXISTS is fine.
        char path[MAX_PATH];
        if (sprintf_s(path, "%s\\shutu_vcam_trace.log", dir) <= 0) {
            return;
        }
        FILE* f = nullptr;
        if (fopen_s(&f, path, "a") != 0 || f == nullptr) {
            continue;  // try the next path
        }
        fprintf(f, "%s\n", line);
        fclose(f);
        return;  // first path that opens wins (no dual-file writes)
    }
}

inline void Write(const char* fmt, ...) {
    if (!IsEnabled()) {
        return;  // default-OFF (goal sec 8): no writes, no debug output
    }
    char line[512];
    SYSTEMTIME st;
    GetLocalTime(&st);
    const int n = sprintf_s(line, "[%02u:%02u:%02u.%03u %lu] ",
                            st.wHour, st.wMinute, st.wSecond, st.wMilliseconds,
                            GetCurrentProcessId());
    if (n <= 0) {
        return;
    }
    va_list args;
    va_start(args, fmt);
    (void)vsnprintf_s(line + n, sizeof(line) - (size_t)n, _TRUNCATE, fmt, args);
    va_end(args);
    EmitLine(line);
}

}  // namespace shutu_trace

#endif  // SHUTU_TRACE_H
