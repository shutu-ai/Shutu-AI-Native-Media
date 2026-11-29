// M1-T6 perf instrumentation tests (goal sec 6):
//   - FrameStage wait/copy/publish counters (split of the callback cost)
//   - concurrent Publish/TryCopyLatest stress => callback wait budget proof
//   - PerfSnapshot percentile helpers (nearest-rank semantics)
//   - IpcFrameInput copy_perf ring plumbing (empty-path accounting)
//   - shutu_trace gating semantics (default OFF; env opt-in)
//
// Called from test_main.cpp (same CHECK harness).

#include "../ipc/callback_budget.h"
#include "../ipc/pipe_client.h"
#include "../ipc/pipe_wait.h"
#include "../ipc/placeholder_cache.h"
#include "../ipc/shutu_trace.h"

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

extern int g_checks;
extern int g_failures;
void Check(bool cond, const char* file, int line, const char* what);
#define CHECK(cond) Check((cond), __FILE__, __LINE__, #cond)

namespace {

using namespace shutu_ipc;

// 720p NV12 envelope + payload builder (the M1-T6 negotiated default).
struct TestFrame {
    DecodedEnvelope env{};
    std::vector<uint8_t> payload;
};

TestFrame MakeNv12Frame(uint32_t w, uint32_t h, uint64_t seq) {
    TestFrame f;
    f.env.seq = seq;
    f.env.generation = 1;
    f.env.graph_version = 1;
    f.env.pts_ns = seq * 33333333ULL;
    f.env.duration_ns = 33333333ULL;
    f.env.pixel_format = kPixelFormatNv12;
    f.env.plane_count = 2;
    f.env.width = (uint16_t)w;
    f.env.height = (uint16_t)h;
    f.env.planes[0] = PlaneLayout{w, 0};
    f.env.planes[1] = PlaneLayout{w, (uint32_t)(w * h)};
    f.env.payload_len = (uint32_t)(w * h * 3 / 2);
    f.payload.assign((size_t)f.env.payload_len, (uint8_t)(seq & 0xFF));
    return f;
}

void TestPercentileHelpers() {
    // Empty ring => zeros.
    PerfSnapshot p0 = MakePerfSnapshot(nullptr, 0);
    CHECK(p0.count == 0);
    CHECK(p0.ns_p50 == 0.0 && p0.ns_p95 == 0.0 && p0.ns_p99 == 0.0);
    CHECK(p0.ns_max == 0);

    // Single sample: every quantile collapses to it.
    const uint64_t one[] = {12345};
    PerfSnapshot p1 = MakePerfSnapshot(one, 1);
    CHECK(p1.count == 1);
    CHECK(p1.ns_p50 == 12345.0 && p1.ns_p95 == 12345.0 && p1.ns_p99 == 12345.0);
    CHECK(p1.ns_max == 12345);

    // Ascending 100..1000 (values = (i+1)*100): exact nearest-rank anchors,
    // idx = trunc(q*(n-1) + 0.5).
    uint64_t asc[10];
    for (size_t i = 0; i < 10; ++i) asc[i] = (i + 1) * 100;
    CHECK(SortedNsPercentile(asc, 10, 0.0) == 100.0);    // idx = trunc(0.5) = 0
    CHECK(SortedNsPercentile(asc, 10, 0.50) == 600.0);   // idx = trunc(5.0) = 5
    CHECK(SortedNsPercentile(asc, 10, 0.95) == 1000.0);  // idx = trunc(9.05) = 9
    CHECK(SortedNsPercentile(asc, 10, 0.99) == 1000.0);  // idx = trunc(9.41) = 9
    CHECK(SortedNsPercentile(asc, 10, 1.0) == 1000.0);   // idx = trunc(9.5) = 9
    // q clamp: beyond-range quantiles fold into the extremes.
    CHECK(SortedNsPercentile(asc, 10, -1.0) == 100.0);
    CHECK(SortedNsPercentile(asc, 10, 2.0) == 1000.0);
    // n=2: p50 idx = trunc(0.5*1 + 0.5) = 1 -> 200.
    const uint64_t two[] = {100, 200};
    CHECK(SortedNsPercentile(two, 2, 0.50) == 200.0);
    PerfSnapshot p10 = MakePerfSnapshot(asc, 10);
    CHECK(p10.count == 10);
    CHECK(p10.ns_max == 1000);
    CHECK(p10.ns_p50 == 600.0);
    CHECK(p10.ns_p95 == 1000.0);
    CHECK(p10.ns_p99 == 1000.0);
}

void TestStagePerfSplit() {
    FrameStage stage;
    const uint32_t w = 1280, h = 720;

    // No-copy path: Empty attempt increments wait but not copy/publish.
    uint8_t scratch[4];
    uint64_t epoch = 0;
    bool is_new = false;
    DecodedEnvelope env_out{};
    CHECK(stage.TryCopyLatest(scratch, 4, sizeof(scratch), kPixelFormatNv12,
                              w, h, &epoch, &is_new, &env_out) == StageCopy::Empty);
    StagePerf sp = stage.perf();
    CHECK(sp.wait_count == 1);
    CHECK(sp.copy_count == 0);
    CHECK(sp.publish_count == 0);

    // One publish + one Ok copy: publish_count=1, copy_count=1, wait_count=2.
    TestFrame f = MakeNv12Frame(w, h, 1);
    stage.Publish(f.env, f.payload.data(), f.env.payload_len, 0);
    std::vector<uint8_t> dest((size_t)w * h * 3 / 2 + 4096);  // pitch slack
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out) == StageCopy::Ok);
    CHECK(is_new);
    CHECK(env_out.seq == 1);
    sp = stage.perf();
    CHECK(sp.publish_count == 1);
    CHECK(sp.copy_count == 1);
    CHECK(sp.wait_count == 2);
    // Maxes never exceed their totals (count>=1 invariant).
    CHECK(sp.publish_ns_max <= sp.publish_ns_total);
    CHECK(sp.copy_ns_max <= sp.copy_ns_total);
    // Publish of 1.4MB must appear as real work (>0).
    CHECK(sp.publish_ns_total > 0);
    CHECK(sp.copy_ns_total > 0);

    // Same epoch again => redelivery (is_new=false), copy still counts.
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out) == StageCopy::Ok);
    CHECK(!is_new);
    sp = stage.perf();
    CHECK(sp.copy_count == 2);
    CHECK(sp.wait_count == 3);

    // Format mismatch: wait increments, copy does not.
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatBgra, w, h, &epoch, &is_new,
                              &env_out) == StageCopy::FormatMismatch);
    sp = stage.perf();
    CHECK(sp.wait_count == 4);
    CHECK(sp.copy_count == 2);

    // Payload integrity: NV12 row-copy preserves the per-seq fill byte.
    TestFrame g = MakeNv12Frame(w, h, 7);
    stage.Publish(g.env, g.payload.data(), g.env.payload_len, 0);
    std::fill(dest.begin(), dest.end(), 0xAA);
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out) == StageCopy::Ok);
    CHECK(env_out.seq == 7);
    bool intact = true;
    for (uint32_t r = 0; r < h && intact; ++r) {
        const uint8_t* row = dest.data() + (size_t)w * r;
        if (row[0] != (7 & 0xFF) || row[w - 1] != (7 & 0xFF)) intact = false;
    }
    CHECK(intact);
}

// Goal sec 6 "stress FrameStage lock-copy": publisher hammering the slot
// while the consumer copies -- the callback-side wait (mutex hold by the
// publisher's staged memcpy) must stay far below the 10ms budget.
// Goal sec 5 (2026-11-24 real-machine finding, run G1-20261116-155907-4428):
// killing the producer mid-stream froze the app on the LAST REAL frame
// forever -- redelivery has no staleness bound, so a dead producer presents
// a frozen image with no degraded signal (goal sec 5 expects the placeholder
// to appear). Contract after the fix: a staged frame older than
// staleness_ms_ (default 1s, riding through transient reconnect gaps) is
// served as Empty => the MF callback takes the placeholder path.
void TestStageStaleness() {
    FrameStage stage;
    const uint32_t w = 320, h = 240;
    std::vector<uint8_t> dest((size_t)w * h * 3 / 2 + 4096);
    uint64_t epoch = 0;
    bool is_new = false;
    DecodedEnvelope env_out{};

    // Fresh frame (published at T=10000, checked at T=10500, grace 1000ms)
    // copies normally with now_ms supplied.
    TestFrame f = MakeNv12Frame(w, h, 1);
    stage.Publish(f.env, f.payload.data(), f.env.payload_len, 10000);
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out, 10500) == StageCopy::Ok);
    CHECK(env_out.seq == 1);

    // Frame age 1001ms > grace => Empty (placeholder path), NOT Ok-redelivery.
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out, 11001) == StageCopy::Empty);
    // Boundary: age exactly == grace is still fresh (strict >).
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out, 11000) == StageCopy::Ok);

    // A republish resets freshness (producer restarted / resumed).
    TestFrame g = MakeNv12Frame(w, h, 2);
    stage.Publish(g.env, g.payload.data(), g.env.payload_len, 12000);
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out, 12100) == StageCopy::Ok);
    CHECK(env_out.seq == 2);

    // Legacy call shape (no now_ms) stays unbounded: existing callers and
    // tests keep the old semantics (0 = no staleness check).
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out) == StageCopy::Ok);

    // Configurable grace: tighten to 100ms and re-check the boundary.
    stage.set_staleness_ms(100);
    TestFrame p = MakeNv12Frame(w, h, 3);
    stage.Publish(p.env, p.payload.data(), p.env.payload_len, 20000);
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out, 20100) == StageCopy::Ok);
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &epoch, &is_new,
                              &env_out, 20101) == StageCopy::Empty);
    // Stale frames still count as Empty regardless of format match state:
    // staleness wins over mismatch (checked before format compare).
    CHECK(stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatBgra, w, h, &epoch, &is_new,
                              &env_out, 90000) == StageCopy::Empty);

    // Reset grace for any later test in this TU.
    stage.set_staleness_ms(FrameStage::kDefaultStalenessMs);
}

void TestStageLockStress() {
    FrameStage stage;
    const uint32_t w = 1280, h = 720;
    TestFrame f = MakeNv12Frame(w, h, 0);
    std::vector<uint8_t> dest((size_t)w * h * 3 / 2 + 4096);

    constexpr uint64_t kPublishes = 300;
    std::atomic<uint64_t> published{0};
    std::atomic<bool> stop{false};
    std::thread pub([&]() {
        for (uint64_t i = 1; i <= kPublishes; ++i) {
            TestFrame p = MakeNv12Frame(w, h, i);
            stage.Publish(p.env, p.payload.data(), p.env.payload_len, 0);
            published.store(i);
        }
        stop.store(true);
    });

    uint64_t epoch = 0;
    bool is_new = false;
    DecodedEnvelope env_out{};
    uint64_t copies = 0;
    while (!stop.load() || copies == 0 || epoch < kPublishes) {
        if (stage.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                                kPixelFormatNv12, w, h, &epoch, &is_new,
                                &env_out) == StageCopy::Ok) {
            copies += 1;
        }
        if (stop.load() && epoch >= kPublishes) break;
    }
    pub.join();

    CHECK(published.load() == kPublishes);
    CHECK(epoch == kPublishes);  // consumer kept up with the publisher
    StagePerf sp = stage.perf();
    CHECK(sp.publish_count == kPublishes);
    CHECK(sp.wait_count >= sp.publish_count);
    // Budget proof (documented 10ms): max observed callback-side wait.
    if (sp.wait_ns_max >= 10ULL * 1000 * 1000) {
        Check(false, __FILE__, __LINE__, "wait_ns_max < 10ms budget");
    }
    std::printf(
        "stage-stress: publishes=%llu copies_ok=%llu wait_avg_ns=%llu "
        "wait_max_ns=%llu copy_avg_ns=%llu copy_max_ns=%llu\n",
        (unsigned long long)sp.publish_count,
        (unsigned long long)copies,
        (unsigned long long)(sp.wait_count ? sp.wait_ns_total / sp.wait_count : 0),
        (unsigned long long)sp.wait_ns_max,
        (unsigned long long)(sp.copy_count ? sp.copy_ns_total / sp.copy_count : 0),
        (unsigned long long)sp.copy_ns_max);
}

void TestCopyPerfRingPlumbing() {
    // Ring plumbing via IpcFrameInput without a live pipe: Empty attempts
    // must NOT enter the ring (Ok-only policy), so copy_perf stays empty.
    ClientConfig cfg;
    DefaultConfig(L"\\\\.\\pipe\\shutu-ci-perf-ring", L"pipe-server.exe", &cfg);
    IpcFrameInput input(cfg);
    CHECK(input.copy_perf().count == 0);

    const uint32_t w = 320, h = 240;
    std::vector<uint8_t> dest((size_t)w * h * 3 / 2);
    bool is_new = false;
    DecodedEnvelope env_out{};
    CHECK(input.TryCopyLatest(dest.data(), (LONG)w, dest.size(),
                              kPixelFormatNv12, w, h, &is_new, &env_out) ==
          StageCopy::Empty);
    PerfSnapshot p = input.copy_perf();
    CHECK(p.count == 0);
    CHECK(p.ns_p50 == 0.0);
    CHECK(input.stage_perf().publish_count == 0);
    CHECK(input.stage_perf().copy_count == 0);
}

// Goal sec 6: the whole-RequestSample ring -- the callback budget is judged on
// this span (entry -> return), independent of the copy-only ring.
void TestReqPerfRing() {
    ClientConfig cfg;
    DefaultConfig(L"\\\\.\\pipe\\shutu-ci-req-ring", L"pipe-server.exe", &cfg);
    IpcFrameInput input(cfg);
    CHECK(input.req_perf().count == 0);

    for (uint64_t ns = 1000; ns <= 5000; ns += 1000) {
        input.RecordReqNs(ns);
    }
    const PerfSnapshot p = input.req_perf();
    CHECK(p.count == 5);
    CHECK(p.ns_p50 == 3000.0);
    CHECK(p.ns_p95 == 5000.0);  // nearest rank: ceil(0.95 * 5) = 5th value
    CHECK(p.ns_p99 == 5000.0);
    CHECK(p.ns_max == 5000.0);

    // The two rings are independent: nothing entered the copy ring.
    CHECK(input.copy_perf().count == 0);
}

// Goal sec 6: the whole-callback budget conversion has ONE definition. The first
// cut of the over-budget counter multiplied milliseconds by 10,000,000 (the
// 100 ns-per-second factor) instead of 1,000,000 ns per millisecond -- a 10 ms
// budget that silently became 100 ms, i.e. exactly the 15-33 ms placeholder
// callbacks it was built to count went uncounted (caught in code review).
void TestCallbackBudget() {
    CHECK(kNsPerMs == 1000000ULL);
    CHECK(kCallbackBudgetMs == 10);
    CHECK(kCallbackBudgetNs == 10000000ULL);

    CHECK(!ExceedsCallbackBudget(0));
    CHECK(!ExceedsCallbackBudget(999999ULL));     // ~1 ms
    CHECK(!ExceedsCallbackBudget(9999999ULL));    // 9.999 ms
    CHECK(!ExceedsCallbackBudget(10000000ULL));   // exactly 10 ms: not over (strict >)
    CHECK(ExceedsCallbackBudget(10000001ULL));    // 10.001 ms
    CHECK(ExceedsCallbackBudget(15000000ULL));    // placeholder callbacks measured on the real machine
    CHECK(ExceedsCallbackBudget(33000000ULL));
    CHECK(ExceedsCallbackBudget(109000000ULL));   // the cold-path callback observed before the fix
    CHECK(!ExceedsCallbackBudget(99999999ULL, 100));  // explicit budget parameter
    CHECK(ExceedsCallbackBudget(100000001ULL, 100));
}

void TestTraceGating() {
    // Marker file presence would make the marker-dependent assertions
    // environment-dependent; detect and downgrade to informational.
    const bool marker_present =
        GetFileAttributesA("C:\\ProgramData\\Shutu\\trace.enabled") !=
        INVALID_FILE_ATTRIBUTES;

    // env=1 always enables ( ProbeNow is uncached).
    SetEnvironmentVariableA("SHUTU_VCAM_TRACE", "1");
    CHECK(shutu_trace::ProbeNow() == TRUE);

    // env=0 does NOT enable by itself; falls through to the marker probe.
    SetEnvironmentVariableA("SHUTU_VCAM_TRACE", "0");
    CHECK(shutu_trace::ProbeNow() == (marker_present ? TRUE : FALSE));

    // Env removed: marker-only decision.
    SetEnvironmentVariableA("SHUTU_VCAM_TRACE", nullptr);
    CHECK(shutu_trace::ProbeNow() == (marker_present ? TRUE : FALSE));
    if (marker_present) {
        std::printf("trace-gating: marker file present on this box "
                    "(marker-dependent assertions informational)\n");
    }
    // Process cache exists independently of ProbeNow (no assertion about its
    // value here -- it depends on box state at first use; documented).
    (void)shutu_trace::IsEnabled();
}

}  // namespace

// Called from test_main.cpp after TestClientCore().
// Goal sec 6 (real-machine 2026-11-24): the upstream test card is re-rendered
// pixel by pixel on EVERY RequestSample that serves a placeholder (~15-33 ms per
// frame at 720p -- 1.5-3x the 10 ms callback budget, and outside the copy-budget
// accounting, which only wrapped TryCopyLatest). Contract after the fix: the
// card is rendered once, outside the callback, and served as row memcpys; the
// card is never served from a half-updated cache (commit-on-success only).
void TestPlaceholderCache() {
    const uint32_t w = 8, h = 4;
    const auto y_at = [&](uint32_t r, uint32_t c) { return (uint8_t)(r * 10 + c); };

    // Synthetic renderer with the upstream CreateFrame shape (compact pitch).
    const auto render_nv12 = [&](BYTE* buf, DWORD len, LONG pitch, ULONG) -> HRESULT {
        if ((size_t)len < (size_t)pitch * h * 3 / 2) {
            return E_INVALIDARG;
        }
        for (uint32_t r = 0; r < h; ++r) {
            for (uint32_t c = 0; c < w; ++c) {
                buf[r * pitch + c] = y_at(r, c);
            }
        }
        BYTE* uv = buf + pitch * h;
        for (uint32_t r = 0; r < h / 2; ++r) {
            for (uint32_t c = 0; c < w; c += 2) {
                uv[r * pitch + c] = (BYTE)(0x80 + r);
                uv[r * pitch + c + 1] = (BYTE)(0x70 + c);
            }
        }
        return S_OK;
    };

    PlaceholderCache cache;
    std::vector<BYTE> dest(w * h * 3 / 2 + 64, 0xCD);
    CHECK(!cache.prepared());
    CHECK(!cache.CopyTo(dest.data(), (LONG)w, dest.size()));  // not prepared: no write
    CHECK(dest[0] == 0xCD);

    CHECK(SUCCEEDED(cache.Prepare(kPixelFormatNv12, w, h, 0, render_nv12)));
    CHECK(cache.prepared());
    CHECK(cache.format() == kPixelFormatNv12);
    CHECK(cache.width() == w && cache.height() == h);
    CHECK(cache.Matches(kPixelFormatNv12, w, h, 0));
    CHECK(!cache.Matches(kPixelFormatNv12, w, h, 1));     // rgb-mask change => re-render
    CHECK(!cache.Matches(kPixelFormatNv12, 640, 360, 0)); // geometry change => re-render
    CHECK(!cache.Matches(kPixelFormatBgra, w, h, 0));

    // NV12 planes land at the MF 2D layout: Y at dest, UV at dest + pitch*h.
    CHECK(cache.CopyTo(dest.data(), (LONG)w, dest.size()));
    for (uint32_t r = 0; r < h; ++r) {
        for (uint32_t c = 0; c < w; ++c) {
            CHECK(dest[r * w + c] == y_at(r, c));
        }
    }
    for (uint32_t r = 0; r < h / 2; ++r) {
        for (uint32_t c = 0; c < w; c += 2) {
            CHECK(dest[w * h + r * w + c] == (BYTE)(0x80 + r));
            CHECK(dest[w * h + r * w + c + 1] == (BYTE)(0x70 + c));
        }
    }

    // Wider destination pitch: rows land at the MF pitch, padding untouched.
    const LONG wide = (LONG)(w + 4);
    std::vector<BYTE> dest2((size_t)wide * h * 3 / 2 + 64, 0xCD);
    CHECK(cache.CopyTo(dest2.data(), wide, dest2.size()));
    for (uint32_t r = 0; r < h; ++r) {
        for (uint32_t c = 0; c < w; ++c) {
            CHECK(dest2[r * wide + c] == y_at(r, c));
        }
        for (LONG c = w; c < wide; ++c) {
            CHECK(dest2[r * wide + c] == 0xCD);
        }
    }
    CHECK(dest2[(size_t)wide * h] == (BYTE)0x80);
    CHECK(dest2[(size_t)wide * h + 1] == (BYTE)0x70);

    // Destination too small: refused, nothing written.
    std::vector<BYTE> small(10, 0xCD);
    CHECK(!cache.CopyTo(small.data(), (LONG)w, small.size()));
    CHECK(small[0] == 0xCD);
    CHECK(!cache.CopyTo(nullptr, (LONG)w, dest.size()));

    // Failing re-render keeps the previous card intact (commit-on-success).
    const auto render_fail = [](BYTE*, DWORD, LONG, ULONG) -> HRESULT { return E_FAIL; };
    CHECK(FAILED(cache.Prepare(kPixelFormatNv12, 640, 360, 0, render_fail)));
    CHECK(cache.Matches(kPixelFormatNv12, w, h, 0));
    CHECK(cache.CopyTo(dest.data(), (LONG)w, dest.size()));
    CHECK(dest[0] == y_at(0, 0));

    // BGRA card.
    const auto render_bgra = [&](BYTE* buf, DWORD, LONG pitch, ULONG mask) -> HRESULT {
        for (uint32_t r = 0; r < h; ++r) {
            for (uint32_t c = 0; c < w; ++c) {
                const uint32_t px = (0xFF000000u | (r << 8) | c) & mask;
                memcpy(buf + r * pitch + (size_t)c * 4, &px, 4);
            }
        }
        return S_OK;
    };
    CHECK(SUCCEEDED(cache.Prepare(kPixelFormatBgra, w, h, 0xFFFFFFFFu, render_bgra)));
    CHECK(cache.Matches(kPixelFormatBgra, w, h, 0xFFFFFFFFu));
    std::vector<BYTE> dest3((size_t)w * h * 4, 0);
    CHECK(cache.CopyTo(dest3.data(), (LONG)(w * 4), dest3.size()));
    {
        uint32_t px = 0;
        memcpy(&px, dest3.data() + ((size_t)2 * w + 3) * 4, 4);
        CHECK(px == (0xFF000000u | (2u << 8) | 3u));
    }

    // Unsupported format / zero geometry: Prepare refuses, cache stays empty.
    PlaceholderCache bad;
    CHECK(FAILED(bad.Prepare(0x77, w, h, 0, render_nv12)));
    CHECK(!bad.prepared());
    CHECK(FAILED(bad.Prepare(kPixelFormatNv12, 0, h, 0, render_nv12)));
    CHECK(!bad.prepared());
    CHECK(FAILED(bad.Prepare(kPixelFormatNv12, w, 0, 0, render_nv12)));
    CHECK(!bad.prepared());

    // Budget: serving a 720p NV12 placeholder must stay far below the 10 ms
    // callback budget (it is two row-memcpy spans; ~0.1-0.3 ms expected).
    PlaceholderCache big;
    const uint32_t W = 1280, H = 720;
    const auto render_720 = [&](BYTE* buf, DWORD len, LONG pitch, ULONG) -> HRESULT {
        if ((size_t)len < (size_t)pitch * H * 3 / 2) {
            return E_INVALIDARG;
        }
        memset(buf, 0x40, (size_t)pitch * H * 3 / 2);
        return S_OK;
    };
    CHECK(SUCCEEDED(big.Prepare(kPixelFormatNv12, W, H, 0, render_720)));
    std::vector<BYTE> dest4((size_t)W * H * 3 / 2 + 4096);
    const uint64_t t0 = QpcNs();
    CHECK(big.CopyTo(dest4.data(), (LONG)W, dest4.size()));
    const uint64_t serveNs = QpcNs() - t0;
    CHECK(dest4[0] == 0x40 && dest4[(size_t)W * H * 3 / 2 - 1] == 0x40);
    std::printf("placeholder-cache: serve_720p_us=%.1f\n", serveNs / 1000.0);
    CHECK(serveNs < 10ULL * 1000 * 1000);
}

// P2-2 (real-machine 2026-11-24, run G1-20261116-155907-4428): the IPC read loop must react to
// data within about a millisecond instead of sleeping a fixed budget. The old loop ended every
// iteration with an unconditional 10 x Sleep(1) -- a 156.25 ms poll period inside the Frame
// Server -- so frames reached MF in batches (handoff p50 58 ms / p95 142 ms; a direct
// asynchronous pipe client sees 5-7 ms).
void TestPipeWait() {
    // A byte-mode pipe pair made in-process (the server end is the one being waited on).
    const std::wstring name =
        L"\\\\.\\pipe\\shutu-wait-test-" + std::to_wstring(GetCurrentProcessId());
    HANDLE server = CreateNamedPipeW(
        name.c_str(), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1,
        65536, 65536, 0, nullptr);
    CHECK(server != INVALID_HANDLE_VALUE);
    HANDLE client = CreateFileW(name.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
                                OPEN_EXISTING, 0, nullptr);
    CHECK(client != INVALID_HANDLE_VALUE);
    CHECK(ConnectNamedPipe(server, nullptr) || GetLastError() == ERROR_PIPE_CONNECTED);
    volatile LONG stop = 0;
    char buf[8];
    DWORD got = 0;

    // 1) Data already waiting: must return at once, not after a fixed sleep.
    CHECK(WriteFile(client, "x", 1, nullptr, nullptr));
    const uint64_t t0 = QpcNs();
    CHECK(WaitForPipeData(server, &stop, 500) == PipeWait::Data);
    const uint64_t immediateUs = (QpcNs() - t0) / 1000;
    std::printf("pipe-wait: data-present return_us=%llu\n", (unsigned long long)immediateUs);
    CHECK(immediateUs < 8000);  // the legacy loop needed >= 10 x Sleep(1) first
    CHECK(ReadFile(server, buf, 1, &got, nullptr) && got == 1);

    // 2) Silence: Timeout after about the budget -- never early, never a coarse-tick multiple.
    const uint64_t t1 = QpcNs();
    CHECK(WaitForPipeData(server, &stop, 30) == PipeWait::Timeout);
    const uint64_t timeoutUs = (QpcNs() - t1) / 1000;
    std::printf("pipe-wait: silence-30ms actual_us=%llu\n", (unsigned long long)timeoutUs);
    CHECK(timeoutUs >= 20000);
    CHECK(timeoutUs < 200000);

    // 3) Data arriving mid-wait: returns Data shortly after the write.
    std::thread writer([&] {
        Sleep(5);
        WriteFile(client, "y", 1, nullptr, nullptr);
    });
    const uint64_t t2 = QpcNs();
    CHECK(WaitForPipeData(server, &stop, 1000) == PipeWait::Data);
    const uint64_t wakeUs = (QpcNs() - t2) / 1000;
    writer.join();
    std::printf("pipe-wait: data-after-5ms return_us=%llu\n", (unsigned long long)wakeUs);
    CHECK(wakeUs >= 3000);    // not before the data exists
    CHECK(wakeUs < 30000);    // within a couple of fine slices, not the whole budget
    CHECK(ReadFile(server, buf, 1, &got, nullptr) && got == 1);

    // 4) Stop requested mid-wait: returns Stop promptly (Stop() must stay bounded).
    std::thread stopper([&] {
        Sleep(5);
        InterlockedExchange(&stop, 1);
    });
    const uint64_t t3 = QpcNs();
    CHECK(WaitForPipeData(server, &stop, 5000) == PipeWait::Stop);
    const uint64_t stopUs = (QpcNs() - t3) / 1000;
    stopper.join();
    std::printf("pipe-wait: stop-after-5ms return_us=%llu\n", (unsigned long long)stopUs);
    CHECK(stopUs >= 3000);
    CHECK(stopUs < 30000);

    // 5) Stop already raised: returns Stop without waiting at all.
    const uint64_t t5 = QpcNs();
    CHECK(WaitForPipeData(server, &stop, 500) == PipeWait::Stop);
    CHECK((QpcNs() - t5) / 1000 < 8000);

    CloseHandle(client);
    CloseHandle(server);

    // 6) FineTimer: a ~1 ms quantum regardless of the system timer resolution.
    FineTimer timer;
    const uint64_t t6 = QpcNs();
    for (int i = 0; i < 20; ++i) {
        timer.Sleep(1);
    }
    const uint64_t twentyMs = (QpcNs() - t6) / 1000;
    std::printf("pipe-wait: fine-timer precise=%d 20x1ms actual_us=%llu\n",
                (int)timer.precise(), (unsigned long long)twentyMs);
    CHECK(twentyMs >= 16000);
    CHECK(twentyMs < 120000);
}

// P2-6 (M1-T8 T1.2): QpcNs used counter * 1e9 / freq in u64 -- at 10 MHz the
// multiplication overflows after ~1845 s (30.7 min) of QPC time; measurements
// straddling the wrap produced dt ≈ u64 max (real-machine finding: stage
// copy_max ≈ u64 max, run G1-20261116-155907-4428). The fix factors the math
// into a pure function with a u128 intermediate. These tests pin the contract
// with values that reproduce the old failure (RED before the fix: QpcToNs did
// not exist and the inline expression wrapped).
void TestQpcToNs() {
    // Sanity: 1 s of QPC time at 10 MHz = 1e9 ns.
    CHECK(shutu_ipc::QpcToNs(10'000'000ULL, 10'000'000ULL) == 1'000'000'000ULL);
    CHECK(shutu_ipc::QpcToNs(0ULL, 10'000'000ULL) == 0ULL);

    // Just below the old u64 wrap point (counter = 1.8446744e10 at 10 MHz):
    // old code returned (counter * 1e9) mod 2^64 ≈ garbage; new code exact.
    {
        const uint64_t c = 18'446'744'000ULL; // ≈ 1844.6744 s at 10 MHz
        // ns = counter x (1e9/freq) = counter x 100 = 1.8446744e12 (old code
        // wrapped at counter > 1.8446744e10 -- this value sits just below).
        const uint64_t expect_ns = 1'844'674'400'000ULL;
        CHECK(shutu_ipc::QpcToNs(c, 10'000'000ULL) == expect_ns);
    }
    // Far beyond the old wrap point (counter = 1e15 at 10 MHz = ~3.17 years):
    // old code wrapped catastrophically; u128 path exact (1e15 ns).
    // counter = 1e15 at 10 MHz (~3.17 years uptime): ns = counter x 100 = 1e17.
    CHECK(shutu_ipc::QpcToNs(1'000'000'000'000'000ULL, 10'000'000ULL) ==
          100'000'000'000'000'000ULL);

    // Non-10MHz frequency: 3.3 MHz-ish (QPC freq is platform-dependent).
    CHECK(shutu_ipc::QpcToNs(33'000'000ULL, 33'000'000ULL) == 1'000'000'000ULL);

    // Degenerate frequency (QueryPerformanceFrequency cannot legally return 0,
    // but the contract rejects it explicitly instead of dividing by zero).
    CHECK(shutu_ipc::QpcToNs(123ULL, 0ULL) == 0ULL);

    // Elapsed inversion rejection: t1 < t0 is invalid (counter reverse order /
    // wrap remnant) and must be REJECTED, never folded into statistics as a
    // wrapped giant value. RecordElapsedNs counts the rejection observably.
    {
        std::atomic<uint64_t> total{0}, maxv{0}, count{0}, invalid{0};
        shutu_ipc::RecordElapsedNs(total, maxv, count, invalid,
                                   /*t0=*/100ULL, /*t1=*/50ULL);
        CHECK(count.load() == 0);
        CHECK(invalid.load() == 1);
        CHECK(total.load() == 0 && maxv.load() == 0);
        shutu_ipc::RecordElapsedNs(total, maxv, count, invalid,
                                   /*t0=*/100ULL, /*t1=*/150ULL);
        CHECK(count.load() == 1);
        CHECK(invalid.load() == 1);
        CHECK(total.load() == 50);
        CHECK(maxv.load() == 50);
    }
}

void TestPerf() {
    TestPercentileHelpers();
    TestStagePerfSplit();
    TestStageStaleness();
    TestStageLockStress();
    TestPlaceholderCache();
    TestCopyPerfRingPlumbing();
    TestReqPerfRing();
    TestCallbackBudget();
    TestPipeWait();
    TestTraceGating();
    TestQpcToNs();
}
