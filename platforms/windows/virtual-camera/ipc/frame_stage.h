// FrameStage -- latest-frame slot + MF 2D-buffer copy (M1-T5).
//
// Single-slot "latest frame wins" stage between the client thread (publisher)
// and the MF RequestSample callback (consumer). Callback waits are bounded by
// construction: the only lock taken is this slot's mutex, held by the
// publisher for the duration of ONE payload memcpy (<= 32 MiB cap, typically
// a 640x480 NV12 ~ 460 KB => tens of microseconds). No pipe waits, no event
// waits, no sleeps in the callback path (AGENTS sec 5 / task field 5-4).
//
// No color/scale conversion in M1-T5: envelope (format, width, height) must
// match the negotiated MF media type exactly; mismatches return a typed
// result so the caller can serve the placeholder path and count the reason.

#ifndef SHUTU_FRAME_STAGE_H
#define SHUTU_FRAME_STAGE_H

// LONG (the MF 2D-buffer pitch type) comes from windows.h; include it here so
// this header is self-sufficient regardless of TU include order.
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

#include "shutu_ipc.h"

#include <atomic>
#include <cstdint>
#include <mutex>
#include <vector>

namespace shutu_ipc {

enum class StageCopy : int {
    Ok = 0,
    Empty = 1,          // nothing staged yet
    FormatMismatch = 2, // envelope pixel format != negotiated MF subtype
    SizeMismatch = 3,   // envelope dimensions != negotiated MF frame size
    DestTooSmall = 4,   // MF buffer cannot hold the frame at its pitch
};

// M1-T6 perf (goal sec 6): stage split of the callback cost. Wait = mutex
// acquire; copy = row memcpy span (Ok attempts only); publish = the producer's
// staged memcpy. All atomics (relaxed): counters only, no ordering semantics.
// P2-6 (M1-T8 T1.2): *_invalid counters -- elapsed rejected because t1 < t0
// (QPC reverse order / wrap remnant). Rejection is explicit and counted:
// never folded into totals, never truncated or silently zeroed.
struct StagePerf {
    uint64_t wait_ns_total = 0;
    uint64_t wait_ns_max = 0;
    uint64_t wait_count = 0;
    uint64_t wait_invalid = 0;
    uint64_t copy_ns_total = 0;
    uint64_t copy_ns_max = 0;
    uint64_t copy_count = 0;
    uint64_t copy_invalid = 0;
    uint64_t publish_ns_total = 0;
    uint64_t publish_ns_max = 0;
    uint64_t publish_count = 0;
    uint64_t publish_invalid = 0;
};

#include <intrin.h>
// P2-6 (M1-T8 T1.2): pure conversion -- the old inline
// `counter * 1e9 / freq` in u64 overflows after ~1845 s of QPC time at the
// common 10 MHz frequency (real machine: stage copy_max ≈ u64 max). The full
// 128-bit product is computed via _umul128/_udiv128 (MSVC x64 intrinsics;
// no u64 intermediate). freq == 0 is rejected as 0 (division guard). A
// quotient that does not fit u64 (uptime > ~584 years) saturates --
// explicitly documented, tested.
inline uint64_t MulDiv64(uint64_t a, uint64_t b, uint64_t d) noexcept {
    if (d == 0) {
        return 0;
    }
    unsigned __int64 hi = 0;
    const unsigned __int64 lo = _umul128(a, b, &hi);
    if (hi >= d) {
        return ~0ULL;
    }
    unsigned __int64 rem = 0;
    return _udiv128(hi, lo, d, &rem);
}

inline uint64_t QpcToNs(uint64_t counter, uint64_t freq) noexcept {
    return MulDiv64(counter, 1000000000ULL, freq);
}

// Elapsed with inversion rejection (P2-6): t1 < t0 is invalid and counted in
// `invalid`, never recorded into the total/max statistics. Self-contained
// (record logic mirrors FrameStage::RecordNs; no private-member dependency).
inline void RecordElapsedNs(std::atomic<uint64_t>& total, std::atomic<uint64_t>& maxv,
                            std::atomic<uint64_t>& count, std::atomic<uint64_t>& invalid,
                            uint64_t t0, uint64_t t1) {
    if (t1 < t0) {
        invalid.fetch_add(1, std::memory_order_relaxed);
        return;
    }
    const uint64_t dt = t1 - t0;
    total.fetch_add(dt, std::memory_order_relaxed);
    uint64_t prev = maxv.load(std::memory_order_relaxed);
    while (dt > prev &&
           !maxv.compare_exchange_weak(prev, dt, std::memory_order_relaxed)) {
    }
    count.fetch_add(1, std::memory_order_relaxed);
}

inline uint64_t QpcNs() {
    LARGE_INTEGER f{}, c{};
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return QpcToNs(static_cast<uint64_t>(c.QuadPart), static_cast<uint64_t>(f.QuadPart));
}

class FrameStage {
public:
    // Goal sec 5 (2026-11-24): a staged frame older than this (in the
    // GetTickCount64 domain of Publish's now_ms) is served as Empty so a
    // dead/stalled producer degrades to the placeholder path instead of
    // freezing the consumer on its last frame forever. The grace rides
    // through transient reconnect gaps (< 1s, seen during camera switching).
    static constexpr uint64_t kDefaultStalenessMs = 1000;

    // Test seam; call before concurrent use (plain member, no locking).
    void set_staleness_ms(uint64_t ms) { staleness_ms_ = ms; }

    // Publisher (client thread). Copies payload into the slot.
    void Publish(const DecodedEnvelope& env, const uint8_t* payload,
                 uint32_t len, uint64_t now_ms) {
        const uint64_t t0 = QpcNs();
        std::lock_guard<std::mutex> lock(m_);
        if (pixels_.size() < len) {
            pixels_.resize(len);
        }
        std::memcpy(pixels_.data(), payload, len);
        env_ = env;
        bytes_ = len;
        published_ms_ = now_ms;
        publish_epoch_ += 1;
        RecordElapsedNs(publish_ns_total_, publish_ns_max_, publish_count_,
                        publish_invalid_, t0, QpcNs());
    }

    uint64_t publish_epoch() const {
        std::lock_guard<std::mutex> lock(m_);
        return publish_epoch_;
    }

    StagePerf perf() const {
        StagePerf p;
        p.wait_ns_total = wait_ns_total_.load(std::memory_order_relaxed);
        p.wait_ns_max = wait_ns_max_.load(std::memory_order_relaxed);
        p.wait_count = wait_count_.load(std::memory_order_relaxed);
        p.wait_invalid = wait_invalid_.load(std::memory_order_relaxed);
        p.copy_ns_total = copy_ns_total_.load(std::memory_order_relaxed);
        p.copy_ns_max = copy_ns_max_.load(std::memory_order_relaxed);
        p.copy_count = copy_count_.load(std::memory_order_relaxed);
        p.copy_invalid = copy_invalid_.load(std::memory_order_relaxed);
        p.publish_ns_total = publish_ns_total_.load(std::memory_order_relaxed);
        p.publish_ns_max = publish_ns_max_.load(std::memory_order_relaxed);
        p.publish_count = publish_count_.load(std::memory_order_relaxed);
        p.publish_invalid = publish_invalid_.load(std::memory_order_relaxed);
        return p;
    }

    // Consumer (MF callback). `dest`/`pitch` come from IMF2DBuffer2
    // Lock2DSize; `dest_len` is the returned buffer span. `want_format` is
    // kPixelFormatNv12 or kPixelFormatBgra; UV plane is assumed at
    // dest + pitch * height (MF NV12 2D layout). `is_new` reports whether
    // this copy advanced past the caller's last-copied epoch.
    StageCopy TryCopyLatest(uint8_t* dest, LONG pitch, size_t dest_len,
                            uint16_t want_format, uint32_t width, uint32_t height,
                            uint64_t* last_copied_epoch, bool* is_new,
                            DecodedEnvelope* env_out,
                            uint64_t now_ms = 0) {
        const uint64_t tw0 = QpcNs();
        std::lock_guard<std::mutex> lock(m_);
        RecordElapsedNs(wait_ns_total_, wait_ns_max_, wait_count_, wait_invalid_,
                        tw0, QpcNs());
        if (bytes_ == 0) {
            return StageCopy::Empty;
        }
        // Staleness gate (goal sec 5): now_ms == 0 keeps the legacy unbounded
        // behavior (existing callers/tests); the production wrapper passes
        // NowMs(). Checked before format compares -- a stale frame is served
        // as Empty regardless of geometry, so the consumer counts a
        // placeholder instead of presenting a frozen image.
        if (now_ms != 0 && published_ms_ != 0 &&
            now_ms - published_ms_ > staleness_ms_) {
            return StageCopy::Empty;
        }
        if (env_.pixel_format != want_format) {
            return StageCopy::FormatMismatch;
        }
        if (env_.width != width || env_.height != height) {
            return StageCopy::SizeMismatch;
        }
        const uint32_t h = env_.height;
        const uint32_t w = env_.width;
        const uint64_t pitch_u = (uint64_t)(pitch < 0 ? -pitch : pitch);
        const uint64_t tc0 = QpcNs();
        // Row copies never cross planes' bounds; compute the destination span
        // the MF layout requires and refuse anything smaller.
        if (env_.pixel_format == kPixelFormatNv12) {
            const uint64_t need = pitch_u * (uint64_t)h + pitch_u * ((uint64_t)h / 2);
            if (dest_len < need) {
                return StageCopy::DestTooSmall;
            }
            const uint8_t* y_src = pixels_.data() + env_.planes[0].offset;
            CopyRows(dest, pitch_u, y_src, env_.planes[0].stride, w, h);
            const uint8_t* uv_src = pixels_.data() + env_.planes[1].offset;
            uint8_t* uv_dst = dest + pitch_u * (uint64_t)h;
            CopyRows(uv_dst, pitch_u, uv_src, env_.planes[1].stride, w, h / 2);
        } else {  // BGRA
            const uint64_t need = pitch_u * (uint64_t)h;
            if (dest_len < need) {
                return StageCopy::DestTooSmall;
            }
            const uint8_t* src = pixels_.data() + env_.planes[0].offset;
            CopyRows(dest, pitch_u, src, env_.planes[0].stride, w * 4, h);
        }
        RecordElapsedNs(copy_ns_total_, copy_ns_max_, copy_count_, copy_invalid_,
                        tc0, QpcNs());
        *is_new = (publish_epoch_ != *last_copied_epoch);
        *last_copied_epoch = publish_epoch_;
        if (env_out != nullptr) {
            *env_out = env_;
        }
        return StageCopy::Ok;
    }

private:
    static void RecordNs(std::atomic<uint64_t>& total,
                         std::atomic<uint64_t>& maxv,
                         std::atomic<uint64_t>& count, uint64_t dt) {
        total.fetch_add(dt, std::memory_order_relaxed);
        uint64_t prev = maxv.load(std::memory_order_relaxed);
        while (dt > prev &&
               !maxv.compare_exchange_weak(prev, dt, std::memory_order_relaxed)) {
        }
        count.fetch_add(1, std::memory_order_relaxed);
    }

    static void CopyRows(uint8_t* dst, uint64_t dst_pitch, const uint8_t* src,
                         uint32_t src_stride, uint32_t row_bytes, uint32_t rows) {
        for (uint32_t r = 0; r < rows; ++r) {
            std::memcpy(dst + dst_pitch * r, src + (uint64_t)src_stride * r,
                        row_bytes);
        }
    }

    // mutable: publish_epoch() is const but must lock the slot mutex.
    mutable std::mutex m_;
    std::vector<uint8_t> pixels_;
    DecodedEnvelope env_{};
    uint32_t bytes_ = 0;
    uint64_t published_ms_ = 0;
    uint64_t publish_epoch_ = 0;
    uint64_t staleness_ms_ = kDefaultStalenessMs;
    std::atomic<uint64_t> wait_ns_total_{0};
    std::atomic<uint64_t> wait_ns_max_{0};
    std::atomic<uint64_t> wait_count_{0};
    std::atomic<uint64_t> wait_invalid_{0};
    std::atomic<uint64_t> copy_ns_total_{0};
    std::atomic<uint64_t> copy_ns_max_{0};
    std::atomic<uint64_t> copy_count_{0};
    std::atomic<uint64_t> copy_invalid_{0};
    std::atomic<uint64_t> publish_ns_total_{0};
    std::atomic<uint64_t> publish_ns_max_{0};
    std::atomic<uint64_t> publish_count_{0};
    std::atomic<uint64_t> publish_invalid_{0};
};

}  // namespace shutu_ipc

#endif  // SHUTU_FRAME_STAGE_H
