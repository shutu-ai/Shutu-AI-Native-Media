// FrameEnvelope v1 decode + geometry validation (M1-T5).
//
// Rule-for-rule mirror of runtime/media-core/src/envelope.rs (decode_header /
// validate / checked_plane_end). Validation ORDER matters for golden-vector
// error-kind assertions -- do not reorder. Checked 64-bit arithmetic guards
// every plane-end computation (PlaneOverflow on wrap -- overflow contract).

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

// offset(u32) + stride*plane_height, all in u64 with overflow checks.
// Returns false (overflow) instead of wrapping.
bool PlaneEnd(uint32_t offset, uint64_t stride, uint64_t plane_height,
              uint64_t* out) {
    const uint64_t off = offset;
    // stride * plane_height must not exceed UINT64_MAX - off.
    if (plane_height != 0 && stride > (UINT64_MAX - off) / plane_height) {
        return false;
    }
    *out = off + stride * plane_height;
    return true;
}

uint16_t RequiredPlaneCount(uint16_t format) {
    return format == kPixelFormatNv12 ? 2 : 1;
}

}  // namespace

const char* EnvelopeErrName(EnvelopeErr e) {
    switch (e) {
        case EnvelopeErr::Truncated:                return "Truncated";
        case EnvelopeErr::InvalidMagic:             return "InvalidMagic";
        case EnvelopeErr::UnsupportedVersion:       return "UnsupportedVersion";
        case EnvelopeErr::BadFlags:                 return "BadFlags";
        case EnvelopeErr::BadHeaderSize:            return "BadHeaderSize";
        case EnvelopeErr::UnknownPixelFormat:       return "UnknownPixelFormat";
        case EnvelopeErr::InvalidPlaneCount:        return "InvalidPlaneCount";
        case EnvelopeErr::InvalidDimensions:        return "InvalidDimensions";
        case EnvelopeErr::TrailingPlaneDataNotZero: return "TrailingPlaneDataNotZero";
        case EnvelopeErr::PlaneStrideTooSmall:      return "PlaneStrideTooSmall";
        case EnvelopeErr::PlaneOrdering:            return "PlaneOrdering";
        case EnvelopeErr::PlaneOverflow:            return "PlaneOverflow";
        case EnvelopeErr::PayloadTooShort:          return "PayloadTooShort";
        default:                                    return "None";
    }
}

bool DecodeEnvelope(const uint8_t* bytes, size_t len,
                    DecodedEnvelope* out, EnvelopeErr* err) {
    if (err == nullptr || out == nullptr) {
        return true;
    }
    *err = EnvelopeErr::None;

    if (len < kEnvelopeHeaderSize) {
        *err = EnvelopeErr::Truncated;
        return true;
    }
    static const uint8_t kMagic[4] = { 'S', 'V', 'F', 'E' };
    if (std::memcmp(bytes, kMagic, 4) != 0) {
        *err = EnvelopeErr::InvalidMagic;
        return true;
    }
    const uint16_t version = Rd16(bytes, 4);
    if (version != kEnvelopeVersion) {
        *err = EnvelopeErr::UnsupportedVersion;
        return true;
    }
    const uint16_t flags = Rd16(bytes, 6);
    if (flags != 0) {
        *err = EnvelopeErr::BadFlags;
        return true;
    }
    const uint32_t header_size = Rd32(bytes, 8);
    if (header_size != kEnvelopeHeaderSize) {
        *err = EnvelopeErr::BadHeaderSize;
        return true;
    }
    const uint16_t format = Rd16(bytes, 48);
    if (format != kPixelFormatNv12 && format != kPixelFormatBgra) {
        *err = EnvelopeErr::UnknownPixelFormat;
        return true;
    }
    const uint16_t plane_count = Rd16(bytes, 50);
    if (plane_count != RequiredPlaneCount(format)) {
        *err = EnvelopeErr::InvalidPlaneCount;
        return true;
    }

    out->seq = Rd64(bytes, 16);
    out->generation = Rd64(bytes, 24);
    out->pts_ns = Rd64(bytes, 32);
    out->duration_ns = Rd64(bytes, 40);
    out->graph_version = Rd64(bytes, 56);
    out->pixel_format = format;
    out->plane_count = plane_count;
    out->width = Rd16(bytes, 52);
    out->height = Rd16(bytes, 54);
    out->payload_len = Rd32(bytes, 12);
    for (size_t slot = 0; slot < kMaxPlanes; ++slot) {
        const size_t base = kPlaneTableOffset + slot * 8;
        out->planes[slot].stride = Rd32(bytes, base);
        out->planes[slot].offset = Rd32(bytes, base + 4);
    }

    // ---- validate() (order-sensitive) ----
    // 1. Trailing unused plane slots must be all zero.
    const size_t declared = plane_count;
    for (size_t slot = declared; slot < kMaxPlanes; ++slot) {
        if (out->planes[slot].stride != 0 || out->planes[slot].offset != 0) {
            *err = EnvelopeErr::TrailingPlaneDataNotZero;
            return true;
        }
    }
    // 2. Nonzero dimensions.
    if (out->width == 0 || out->height == 0) {
        *err = EnvelopeErr::InvalidDimensions;
        return true;
    }
    const uint64_t w = out->width;
    const uint64_t h = out->height;
    uint64_t required = 0;

    if (format == kPixelFormatNv12) {
        const PlaneLayout& y = out->planes[0];
        const PlaneLayout& uv = out->planes[1];
        if ((uint64_t)y.stride < w) {
            *err = EnvelopeErr::PlaneStrideTooSmall;   // plane 0
            return true;
        }
        if ((uint64_t)uv.stride < w) {
            *err = EnvelopeErr::PlaneStrideTooSmall;   // plane 1
            return true;
        }
        uint64_t y_end = 0;
        if (!PlaneEnd(y.offset, y.stride, h, &y_end)) {
            *err = EnvelopeErr::PlaneOverflow;
            return true;
        }
        if ((uint64_t)uv.offset < y_end) {
            *err = EnvelopeErr::PlaneOrdering;
            return true;
        }
        const uint64_t chroma_h = (h + 1) / 2;         // div_ceil(2)
        uint64_t uv_end = 0;
        if (!PlaneEnd(uv.offset, uv.stride, chroma_h, &uv_end)) {
            *err = EnvelopeErr::PlaneOverflow;
            return true;
        }
        required = y_end > uv_end ? y_end : uv_end;
    } else {  // BGRA single plane
        const PlaneLayout& p = out->planes[0];
        const uint64_t min_stride = w * 4;             // u64; w<=65535 no overflow
        if ((uint64_t)p.stride < min_stride) {
            *err = EnvelopeErr::PlaneStrideTooSmall;
            return true;
        }
        uint64_t p_end = 0;
        if (!PlaneEnd(p.offset, p.stride, h, &p_end)) {
            *err = EnvelopeErr::PlaneOverflow;
            return true;
        }
        required = p_end;
    }

    if (required > (uint64_t)out->payload_len) {
        *err = EnvelopeErr::PayloadTooShort;
        return true;
    }
    return false;  // valid
}

}  // namespace shutu_ipc
