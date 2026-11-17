// M1-T6 perf instrumentation tests (goal sec 6):
//   - FrameStage wait/copy/publish counters (split of the callback cost)
//   - concurrent Publish/TryCopyLatest stress => callback wait budget proof
//   - PerfSnapshot percentile helpers (nearest-rank semantics)
//   - IpcFrameInput copy_perf ring plumbing (empty-path accounting)
//   - shutu_trace gating semantics (default OFF; env opt-in)
//
// Called from test_main.cpp (same CHECK harness).

#include "../ipc/pipe_client.h"
#include "../ipc/shutu_trace.h"

#include <algorithm>
#include <atomic>
#include <cstdio>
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
    uint64_t epoch = 0;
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
void TestPerf() {
    TestPercentileHelpers();
    TestStagePerfSplit();
    TestStageLockStress();
    TestCopyPerfRingPlumbing();
    TestTraceGating();
}
