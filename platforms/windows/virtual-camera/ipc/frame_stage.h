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

class FrameStage {
public:
    // Publisher (client thread). Copies payload into the slot.
    void Publish(const DecodedEnvelope& env, const uint8_t* payload,
                 uint32_t len, uint64_t now_ms) {
        std::lock_guard<std::mutex> lock(m_);
        if (pixels_.size() < len) {
            pixels_.resize(len);
        }
        std::memcpy(pixels_.data(), payload, len);
        env_ = env;
        bytes_ = len;
        published_ms_ = now_ms;
        publish_epoch_ += 1;
    }

    uint64_t publish_epoch() const {
        std::lock_guard<std::mutex> lock(m_);
        return publish_epoch_;
    }

    // Consumer (MF callback). `dest`/`pitch` come from IMF2DBuffer2
    // Lock2DSize; `dest_len` is the returned buffer span. `want_format` is
    // kPixelFormatNv12 or kPixelFormatBgra; UV plane is assumed at
    // dest + pitch * height (MF NV12 2D layout). `is_new` reports whether
    // this copy advanced past the caller's last-copied epoch.
    StageCopy TryCopyLatest(uint8_t* dest, LONG pitch, size_t dest_len,
                            uint16_t want_format, uint32_t width, uint32_t height,
                            uint64_t* last_copied_epoch, bool* is_new,
                            DecodedEnvelope* env_out) {
        std::lock_guard<std::mutex> lock(m_);
        if (bytes_ == 0) {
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
        *is_new = (publish_epoch_ != *last_copied_epoch);
        *last_copied_epoch = publish_epoch_;
        if (env_out != nullptr) {
            *env_out = env_;
        }
        return StageCopy::Ok;
    }

private:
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
};

}  // namespace shutu_ipc

#endif  // SHUTU_FRAME_STAGE_H
