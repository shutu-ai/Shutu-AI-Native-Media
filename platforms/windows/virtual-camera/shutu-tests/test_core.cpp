// ClientCore unit tests (M1-T5) -- degradation state machine, replay anchor,
// heartbeat/timeout timers, handshake sequencing. Pure C++ (no Win32 pipes).
//
// Fixture encoders build valid BGRA 4x4 frame records (mirrors Rust
// client.rs tests' env_of: seq/gen variable, payload 64 bytes of 0xA5).
// Handshake is driven by feeding a HELLO_ACK record body built here.

#include "../ipc/client_core.h"
#include "../ipc/pipe_client.h"   // NormalizePipeName

#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

extern int g_checks;
extern int g_failures;
void Check(bool cond, const char* file, int line, const char* what);
#define CHECK(cond) Check((cond), __FILE__, __LINE__, #cond)
#define CHECK_MSG(cond, msg) Check((cond), __FILE__, __LINE__, msg)

namespace {

using namespace shutu_ipc;

ClientConfig TestCfg() {
    ClientConfig cfg;
    DefaultConfig(L"\\\\.\\pipe\\shutu-test", L"pipe-server.exe", &cfg);
    cfg.resync_after_consecutive_rejects = 90;
    return cfg;
}

// ---- fixture encoders ----

void Wr32(std::vector<uint8_t>* b, uint32_t v) {
    for (int i = 0; i < 4; ++i) b->push_back((uint8_t)((v >> (8 * i)) & 0xFF));
}
void Wr16(std::vector<uint8_t>* b, uint16_t v) {
    b->push_back((uint8_t)(v & 0xFF));
    b->push_back((uint8_t)(v >> 8));
}
void Wr64(std::vector<uint8_t>* b, uint64_t v) {
    for (int i = 0; i < 8; ++i) b->push_back((uint8_t)((v >> (8 * i)) & 0xFF));
}

// Minimal VALID BGRA 4x4 envelope (stride 16, offset 0, payload 64).
void AppendEnvelope(std::vector<uint8_t>* b, uint64_t seq, uint64_t gen) {
    const uint8_t magic[4] = {'S', 'V', 'F', 'E'};
    b->insert(b->end(), magic, magic + 4);
    Wr16(b, 1);            // version
    Wr16(b, 0);            // flags
    Wr32(b, 96);           // header_size
    Wr32(b, 64);           // payload_len
    Wr64(b, seq);          // seq
    Wr64(b, gen);          // generation
    Wr64(b, seq * 33333333ull);  // pts_ns
    Wr64(b, 33333333ull);  // duration_ns
    Wr16(b, 2);            // BGRA
    Wr16(b, 1);            // plane_count
    Wr16(b, 4);            // width
    Wr16(b, 4);            // height
    Wr64(b, 1);            // graph_version
    Wr32(b, 16);           // plane0 stride
    Wr32(b, 0);            // plane0 offset
    for (int i = 0; i < 24; ++i) b->push_back(0);  // planes 1..3 + pad
}

std::vector<uint8_t> FrameRecord(uint64_t seq, uint64_t gen, uint8_t fill) {
    std::vector<uint8_t> rec;
    Wr32(&rec, 96 + 64);   // body_len
    Wr16(&rec, 0x0001);    // FRAME
    Wr16(&rec, 1);         // header_version
    AppendEnvelope(&rec, seq, gen);
    for (int i = 0; i < 64; ++i) rec.push_back(fill);
    return rec;
}

std::vector<uint8_t> HelloAckRecord(uint32_t server_pid, uint64_t nonce,
                                    uint8_t challenge_seed) {
    std::vector<uint8_t> rec;
    Wr32(&rec, 48);
    Wr16(&rec, 0x0102);
    Wr16(&rec, 1);
    Wr16(&rec, 1);             // proto_ver
    Wr16(&rec, 0);             // reserved
    Wr32(&rec, server_pid);
    Wr64(&rec, nonce);
    for (int i = 0; i < 32; ++i) rec.push_back((uint8_t)(challenge_seed + i));
    return rec;
}

std::vector<uint8_t> SimpleRecord(uint16_t kind, std::vector<uint8_t> body) {
    std::vector<uint8_t> rec;
    Wr32(&rec, (uint32_t)body.size());
    Wr16(&rec, kind);
    Wr16(&rec, 1);
    rec.insert(rec.end(), body.begin(), body.end());
    return rec;
}

std::vector<uint8_t> HeartbeatBody(uint64_t counter) {
    std::vector<uint8_t> b;
    Wr64(&b, counter);
    Wr64(&b, 0);
    return b;
}

std::vector<uint8_t> ShutdownBody(uint32_t reason) {
    std::vector<uint8_t> b;
    Wr32(&b, reason);
    Wr32(&b, 0);
    return b;
}

std::vector<uint8_t> ErrorBody(uint32_t code, uint64_t seq) {
    std::vector<uint8_t> b;
    Wr32(&b, code);
    Wr32(&b, 0);
    Wr64(&b, seq);
    return b;
}

struct CountingSink : FrameSink {
    int frames = 0;
    uint64_t last_seq = 0;
    std::vector<uint8_t> last_payload;
    void OnFrame(const DecodedEnvelope& env, const uint8_t* payload,
                 uint32_t len, uint64_t) override {
        frames += 1;
        last_seq = env.seq;
        last_payload.assign(payload, payload + len);
    }
};

// Completes the handshake on a fresh core (expects OUR pid == server_pid=77).
// `client_nonce` documents the nonce the core was seeded with (SetRandomNonce)
// for readability; HELLO_ACK carries the SERVER's nonce -- there is no
// client-nonce echo in the ack (control.rs: the client echoes the CHALLENGE).
void Handshake(ClientCore& core, uint64_t now_ms, uint64_t client_nonce) {
    // Drain HELLO queued by OnConnected before completing the handshake
    // (PopOutbound yields one record per call).
    uint8_t io[64];
    size_t written = 0;
    while (core.PopOutbound(io, sizeof(io), &written)) {
    }
    std::vector<uint8_t> ack = HelloAckRecord(77, client_nonce, 0x40);
    core.OnBytes(ack.data(), ack.size());
    // CONFIRM should now be queued.
    CHECK(core.PopOutbound(io, sizeof(io), &written));
    CHECK(written == 8 + 48);
    CHECK(core.phase() == Phase::Serving);
    (void)now_ms;
}

}  // namespace

void TestClientCore() {
    using namespace shutu_ipc;

    // 1. Happy path: handshake -> frames accepted in order.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(42);
        CountingSink sink;
        core.SetSink(&sink);
        core.OnConnecting();
        core.OnConnected(77);
        CHECK(core.phase() == Phase::Handshaking);
        // HELLO queued.
        uint8_t io[64];
        size_t written = 0;
        CHECK(core.PopOutbound(io, sizeof(io), &written));
        CHECK(written == 8 + 32);
        CHECK(core.ShouldOpenConnection() == false);
        Handshake(core, 0, 42);
        std::vector<uint8_t> f = FrameRecord(1, 1, 0xA5);
        core.OnBytes(f.data(), f.size());
        std::vector<uint8_t> f2 = FrameRecord(2, 1, 0x5A);
        core.OnBytes(f2.data(), f2.size());
        const ClientStats s = core.stats();
        CHECK(s.delivered_total == 2);
        CHECK(s.invalid_total == 0);
        CHECK(s.last_seq == 2);
        CHECK(s.bytes_total == (8 + 48) + 2 * (8 + 96 + 64));  // ack + 2 frames
        CHECK(sink.frames == 2);
        CHECK(sink.last_payload.size() == 64);
        CHECK(sink.last_payload[0] == 0x5A);
        CHECK(core.health() == Health::Live);
    }

    // 2. Handshake: server_pid mismatch -> fail-closed.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        uint8_t io[64];
        size_t written = 0;
        (void)core.PopOutbound(io, sizeof(io), &written);
        std::vector<uint8_t> ack = HelloAckRecord(78, 0x1234, 0x40);  // wrong pid
        core.OnBytes(ack.data(), ack.size());
        CHECK(core.ShouldDropConnection());
        CHECK(std::strcmp(core.drop_reason(), "server pid mismatch") == 0);
    }

    // 3. Frame before handshake completes -> fail-closed.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        std::vector<uint8_t> f = FrameRecord(1, 1, 0);
        core.OnBytes(f.data(), f.size());
        CHECK(core.ShouldDropConnection());
    }

    // 4. Server HELLO (direction violation) after handshake -> fail-closed.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> body;
        Wr16(&body, 1); Wr16(&body, 0); Wr32(&body, 5); Wr64(&body, 7);
        Wr64(&body, 9); Wr32(&body, 1); Wr32(&body, 0);
        std::vector<uint8_t> rec = SimpleRecord(0x0101, body);
        core.OnBytes(rec.data(), rec.size());
        CHECK(core.ShouldDropConnection());
        CHECK(std::strcmp(core.drop_reason(), "unexpected control from server") == 0);
    }

    // 5. Replay anchor: same-gen regress / gen regress rejected; gen advance resets.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> f1 = FrameRecord(1, 1, 1);
        std::vector<uint8_t> f2 = FrameRecord(2, 1, 2);
        core.OnBytes(f1.data(), f1.size());
        core.OnBytes(f2.data(), f2.size());
        core.OnBytes(f2.data(), f2.size());          // same-gen replay
        std::vector<uint8_t> f0 = FrameRecord(1, 1, 3);
        core.OnBytes(f0.data(), f0.size());          // same-gen regress
        std::vector<uint8_t> f3 = FrameRecord(9, 0, 4);
        core.OnBytes(f3.data(), f3.size());          // generation regress
        std::vector<uint8_t> f4 = FrameRecord(1, 2, 5);
        core.OnBytes(f4.data(), f4.size());          // gen advance: accepted
        const ClientStats s = core.stats();
        CHECK(s.delivered_total == 3);
        CHECK(s.invalid_total == 3);
        CHECK(s.last_generation == 2);
        CHECK(s.last_seq == 1);
    }

    // 6. Resync valve: cfg threshold rejects then re-anchor.
    {
        ClientConfig cfg = TestCfg();
        cfg.resync_after_consecutive_rejects = 5;
        ClientCore core(cfg);
        core.SetRandomNonce(1);
        CountingSink sink;
        core.SetSink(&sink);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> a = FrameRecord(1, 1, 1);
        std::vector<uint8_t> b = FrameRecord(2, 1, 2);
        core.OnBytes(a.data(), a.size());
        core.OnBytes(b.data(), b.size());
        // Server restarted without generation advance: gen1 seq2 again x5.
        for (int i = 0; i < 4; ++i) {
            core.OnBytes(b.data(), b.size());
        }
        CHECK(core.stats().invalid_total == 4);
        CHECK(core.stats().anchor_resets == 0);
        core.OnBytes(b.data(), b.size());            // 5th consecutive -> resync
        const ClientStats s = core.stats();
        CHECK(s.anchor_resets == 1);
        CHECK(s.delivered_total == 3);               // 2 + resync-accepted frame
        CHECK(sink.frames == 3);
        CHECK(s.last_seq == 2);
    }

    // 7. Degradation: disconnect -> Degraded; reconnect + frame -> Live.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> f = FrameRecord(1, 1, 1);
        core.OnBytes(f.data(), f.size());
        CHECK(core.health() == Health::Live);
        core.OnDisconnected();
        CHECK(core.health() == Health::Degraded);
        CHECK(core.ShouldReconnect());
        // Anchor preserved across reconnect.
        core.OnConnecting();
        CHECK(core.stats().reconnects == 1);
        core.OnConnected(77);
        uint8_t io[64];
        size_t written = 0;
        CHECK(core.PopOutbound(io, sizeof(io), &written));
        Handshake(core, 0, 1);
        std::vector<uint8_t> replay = FrameRecord(1, 1, 1);
        core.OnBytes(replay.data(), replay.size());  // rejected (anchor kept)
        CHECK(core.stats().invalid_total == 1);
        std::vector<uint8_t> fresh = FrameRecord(1, 2, 1);
        core.OnBytes(fresh.data(), fresh.size());
        CHECK(core.stats().delivered_total == 2);
        CHECK(core.health() == Health::Live);
    }

    // 8. SHUTDOWN message -> graceful drop; reconnect scheduled (resident).
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> rec = SimpleRecord(0x0107, ShutdownBody(1));
        core.OnBytes(rec.data(), rec.size());
        CHECK(core.ShouldDropConnection());
        CHECK(std::strcmp(core.drop_reason(), "server shutdown") == 0);
        core.OnDisconnected();
        CHECK(core.ShouldReconnect());
        core.OnStopped();
        CHECK(!core.ShouldReconnect());
        CHECK(core.phase() == Phase::Idle);
    }

    // 9. ERROR message -> last_server_error_code recorded + drop.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> rec = SimpleRecord(0x0108, ErrorBody(0x00010006, 7));
        core.OnBytes(rec.data(), rec.size());
        CHECK(core.ShouldDropConnection());
        CHECK(core.last_server_error_code() == 0x00010006);
    }

    // 10. Heartbeat cadence + record read timeout.
    {
        ClientConfig cfg = TestCfg();
        cfg.heartbeat_interval_ms = 100;
        cfg.record_read_timeout_ms = 1000;
        ClientCore core(cfg);
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        core.OnTick(50);      // no HB yet
        uint8_t io[64];
        size_t written = 0;
        CHECK(!core.PopOutbound(io, sizeof(io), &written));
        core.OnTick(150);     // 100ms elapsed -> HB due
        CHECK(core.PopOutbound(io, sizeof(io), &written));
        CHECK(written == 8 + 16);
        // Feed HB-shaped inbound bytes to refresh last_rx.
        std::vector<uint8_t> rec = SimpleRecord(0x0104, HeartbeatBody(1));
        core.OnBytes(rec.data(), rec.size());
        core.OnTick(1100);    // 950ms since rx < 1000 -> alive
        CHECK(!core.ShouldDropConnection());
        core.OnTick(1300);    // 1150ms since rx -> timeout
        CHECK(core.ShouldDropConnection());
        CHECK(std::strcmp(core.drop_reason(), "record read timeout") == 0);
    }

    // 11. Handshake deadline.
    {
        ClientConfig cfg = TestCfg();
        cfg.handshake_timeout_ms = 500;
        ClientCore core(cfg);
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        core.OnTick(0);
        core.OnTick(499);
        CHECK(!core.ShouldDropConnection());
        core.OnTick(500);
        CHECK(core.ShouldDropConnection());
        CHECK(std::strcmp(core.drop_reason(), "handshake timeout") == 0);
    }

    // 12. Bad record (unknown kind) -> corrupt counted + drop.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> bad = SimpleRecord(0x0200, {'x', 'x', 'x', 'x'});
        core.OnBytes(bad.data(), bad.size());
        CHECK(core.ShouldDropConnection());
        CHECK(core.stats().corrupt_total == 1);
    }

    // 13. Partial record: bytes accumulate across OnBytes calls.
    {
        ClientCore core(TestCfg());
        core.SetRandomNonce(1);
        CountingSink sink;
        core.SetSink(&sink);
        core.OnConnecting();
        core.OnConnected(77);
        Handshake(core, 0, 1);
        std::vector<uint8_t> f = FrameRecord(1, 1, 0xC7);
        core.OnBytes(f.data(), 10);
        core.OnBytes(f.data() + 10, f.size() - 10);
        CHECK(sink.frames == 1);
        CHECK(sink.last_seq == 1);
    }

    // 14. Config defaults invariants (heartbeat < handshake timeout etc.).
    {
        ClientConfig cfg;
        DefaultConfig(L"\\\\.\\pipe\\x", L"s.exe", &cfg);
        CHECK(cfg.session_id == 1 && cfg.track_id == 1);
        CHECK(cfg.heartbeat_interval_ms < cfg.handshake_timeout_ms);
        CHECK(cfg.connect_retry_count > 0);
        wchar_t buf[128];
        CHECK(NormalizePipeName(L"shutu-x", buf, 128));
        CHECK(wcscmp(buf, L"\\\\.\\pipe\\shutu-x") == 0);
        CHECK(NormalizePipeName(L"\\.\\pipe\\shutu-x", buf, 128));
        CHECK(wcscmp(buf, L"\\\\.\\pipe\\shutu-x") == 0);
        CHECK(NormalizePipeName(L"\\\\.\\pipe\\shutu-x", buf, 128));
        CHECK(wcscmp(buf, L"\\\\.\\pipe\\shutu-x") == 0);
        CHECK(!NormalizePipeName(L"", buf, 128));
    }

    std::printf("core tests done: checks=%d failures=%d\n", g_checks, g_failures);
}
