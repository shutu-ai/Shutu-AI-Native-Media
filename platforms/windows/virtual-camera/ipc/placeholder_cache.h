// PlaceholderCache -- pre-rendered degraded-presentation card (M1-T6, goal sec 6).
//
// Why this exists (real-machine finding 2026-11-24, run G1-20261116-155907-4428):
// the upstream SimpleFrameGenerator re-renders its test card pixel by pixel on
// EVERY call -- at 720p a 921,600-pixel gradient, a per-pixel RGB32->NV12
// conversion and a 3.7 MB scratch allocation -- all inside the MF RequestSample
// callback. Measured there: ~15-33 ms per placeholder, i.e. 1.5-3x the 10 ms
// callback budget on every degraded frame, and invisible to the copy-budget
// accounting (which only wrapped TryCopyLatest; budget_viol stayed 0).
//
// Contract: the card is rendered ONCE, outside the callback (Prepare), and
// served as row memcpys (CopyTo). A re-render only commits on success, so a
// failed re-render never leaves a half-updated card.
//
// Threading: not internally synchronized -- the owner serializes access
// (SimpleMediaStream holds its stream lock for both Prepare and CopyTo).
// Geometry: top-down, minimal source pitch; the destination may be wider
// (rows land at the caller's pitch, padding untouched). A negative destination
// pitch is treated by magnitude -- the same assumption FrameStage and the
// upstream generator make.

#ifndef SHUTU_PLACEHOLDER_CACHE_H
#define SHUTU_PLACEHOLDER_CACHE_H

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

#include "shutu_ipc.h"

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <utility>
#include <vector>

namespace shutu_ipc {

class PlaceholderCache {
public:
    // Render the card once. `render` has the upstream CreateFrame shape and
    // draws ONE frame into a compact buffer (pitch = minimal row bytes).
    // Returns E_INVALIDARG for an unsupported format or zero geometry, or the
    // renderer's HRESULT; the previous card survives any failure.
    template <class RenderFn>
    HRESULT Prepare(uint16_t format, uint32_t width, uint32_t height,
                    uint32_t rgb_mask, RenderFn&& render) {
        const size_t row = RowBytes(format, width);
        const size_t bytes = TotalBytes(format, width, height);
        if (row == 0 || bytes == 0) {
            return E_INVALIDARG;
        }
        std::vector<uint8_t> next(bytes);
        const HRESULT hr = render(next.data(), (DWORD)bytes, (LONG)row, rgb_mask);
        if (FAILED(hr)) {
            return hr;
        }
        frame_.swap(next);
        row_bytes_ = row;
        format_ = format;
        width_ = width;
        height_ = height;
        rgb_mask_ = rgb_mask;
        return S_OK;
    }

    bool prepared() const { return !frame_.empty(); }
    bool Matches(uint16_t format, uint32_t width, uint32_t height,
                 uint32_t rgb_mask) const {
        return prepared() && format == format_ && width == width_ &&
               height == height_ && rgb_mask == rgb_mask_;
    }

    // Copy the card into an MF 2D buffer (NV12: Y at dest, UV at
    // dest + pitch*height; BGRA: rows at dest). Returns false and writes
    // nothing if not prepared, or if `dest_len` cannot hold the frame.
    bool CopyTo(uint8_t* dest, LONG pitch, size_t dest_len) const {
        if (!prepared() || dest == nullptr || pitch == 0) {
            return false;
        }
        const uint64_t pitch_u = (uint64_t)(pitch < 0 ? -(int64_t)pitch : (int64_t)pitch);
        if (pitch_u < row_bytes_ || (uint64_t)dest_len < NeedBytes(pitch_u)) {
            return false;
        }
        const uint8_t* src = frame_.data();
        CopyRows(dest, pitch_u, src, row_bytes_, height_);
        if (format_ == kPixelFormatNv12) {
            CopyRows(dest + pitch_u * height_, pitch_u, src + row_bytes_ * height_,
                     row_bytes_, height_ / 2);
        }
        return true;
    }

    uint16_t format() const { return format_; }
    uint32_t width() const { return width_; }
    uint32_t height() const { return height_; }

private:
    static size_t RowBytes(uint16_t format, uint32_t width) {
        switch (format) {
        case kPixelFormatNv12:
            return width;
        case kPixelFormatBgra:
            return (size_t)width * 4;
        default:
            return 0;  // unsupported
        }
    }

    static size_t TotalBytes(uint16_t format, uint32_t width, uint32_t height) {
        const size_t row = RowBytes(format, width);
        if (row == 0 || width == 0 || height == 0) {
            return 0;
        }
        return format == kPixelFormatNv12
                   ? row * ((size_t)height + (size_t)(height / 2))
                   : row * (size_t)height;
    }

    uint64_t NeedBytes(uint64_t pitch_u) const {
        const uint64_t rows =
            format_ == kPixelFormatNv12
                ? (uint64_t)height_ + (uint64_t)(height_ / 2)
                : (uint64_t)height_;
        return pitch_u * rows;
    }

    static void CopyRows(uint8_t* dst, uint64_t dst_pitch, const uint8_t* src,
                         size_t row_bytes, uint32_t rows) {
        for (uint32_t r = 0; r < rows; ++r) {
            memcpy(dst + dst_pitch * r, src + (size_t)row_bytes * r, row_bytes);
        }
    }

    std::vector<uint8_t> frame_;
    size_t row_bytes_ = 0;
    uint16_t format_ = 0;
    uint32_t width_ = 0;
    uint32_t height_ = 0;
    uint32_t rgb_mask_ = 0;
};

}  // namespace shutu_ipc

#endif  // SHUTU_PLACEHOLDER_CACHE_H
