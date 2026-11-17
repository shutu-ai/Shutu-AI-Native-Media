// Golden-vector test runner (M1-T5).
//
// Runs the SAME golden files the Rust side passes (M1-T3 contract rule:
// "the C++ consumer must pass the SAME golden files before implementation"):
//   tests/contract/golden/frame_envelope_v1.txt  -> DecodeEnvelope
//   tests/contract/golden/control_v01.txt        -> DecodeRecord (+ encode)
//
// Usage: ShutuIpcTests.exe <golden_dir>
// Exit code = number of failing checks.

#include "../ipc/shutu_ipc.h"

#include <cstdio>
#include <cstring>
#include <string>
#include <vector>
#include <map>

int g_checks = 0;
int g_failures = 0;

void Check(bool cond, const char* file, int line, const char* what) {
    g_checks += 1;
    if (!cond) {
        g_failures += 1;
        std::printf("FAIL %s:%d  %s\n", file, line, what);
    }
}
#define CHECK(cond) Check((cond), __FILE__, __LINE__, #cond)
#define CHECK_MSG(cond, msg) Check((cond), __FILE__, __LINE__, msg)

static int HexVal(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    return -1;
}

static bool HexToBytes(const std::string& hex, std::vector<uint8_t>* out) {
    if (hex.size() % 2 != 0) return false;
    out->clear();
    out->reserve(hex.size() / 2);
    for (size_t i = 0; i < hex.size(); i += 2) {
        const int hi = HexVal(hex[i]);
        const int lo = HexVal(hex[i + 1]);
        if (hi < 0 || lo < 0) return false;
        out->push_back((uint8_t)((hi << 4) | lo));
    }
    return true;
}

struct Vector {
    std::string name;
    std::string expect_kind;  // empty for VALID
    bool is_valid = false;
    std::vector<uint8_t> bytes;
    std::map<std::string, std::string> fields;
};

static bool ParseGolden(const std::string& path, std::vector<Vector>* out) {
    FILE* f = nullptr;
    if (fopen_s(&f, path.c_str(), "rb") != 0 || f == nullptr) {
        std::printf("cannot open %s\n", path.c_str());
        return false;
    }
    Vector cur;
    bool have_cur = false;
    char line[8192];
    while (fgets(line, sizeof(line), f) != nullptr) {
        std::string s(line);
        while (!s.empty() && (s.back() == '\n' || s.back() == '\r')) s.pop_back();
        if (s.empty() || s[0] == '#') continue;
        if (s.rfind("VALID ", 0) == 0) {
            cur = Vector{};
            cur.is_valid = true;
            cur.name = s.substr(6);
            have_cur = true;
        } else if (s.rfind("ERROR ", 0) == 0) {
            cur = Vector{};
            cur.is_valid = false;
            const size_t sp = s.find(' ', 6);
            cur.name = s.substr(6, sp - 6);
            cur.expect_kind = sp == std::string::npos ? "" : s.substr(sp + 1);
            have_cur = true;
        } else if (s.rfind("HEX ", 0) == 0) {
            std::vector<uint8_t> part;
            if (!HexToBytes(s.substr(4), &part)) {
                std::printf("bad HEX in %s\n", cur.name.c_str());
                fclose(f);
                return false;
            }
            cur.bytes.insert(cur.bytes.end(), part.begin(), part.end());
        } else if (s.rfind("FIELDS ", 0) == 0) {
            size_t pos = 7;
            while (pos < s.size()) {
                const size_t comma = s.find(',', pos);
                const std::string kv = s.substr(
                    pos, comma == std::string::npos ? std::string::npos : comma - pos);
                const size_t eq = kv.find('=');
                if (eq != std::string::npos) {
                    cur.fields[kv.substr(0, eq)] = kv.substr(eq + 1);
                }
                if (comma == std::string::npos) break;
                pos = comma + 1;
            }
        } else if (s == "END") {
            if (have_cur) {
                out->push_back(cur);
                have_cur = false;
            }
        }
    }
    fclose(f);
    return !out->empty();
}

static uint64_t FieldU64(const Vector& v, const char* key) {
    const auto it = v.fields.find(key);
    return it == v.fields.end() ? 0 : std::strtoull(it->second.c_str(), nullptr, 10);
}

static void RunEnvelopeGolden(const std::vector<Vector>& vs) {
    for (const Vector& v : vs) {
        shutu_ipc::DecodedEnvelope env{};
        shutu_ipc::EnvelopeErr err = shutu_ipc::EnvelopeErr::None;
        const bool failed = shutu_ipc::DecodeEnvelope(v.bytes.data(), v.bytes.size(),
                                                      &env, &err);
        if (v.is_valid) {
            const std::string label = "envelope VALID " + v.name;
            CHECK_MSG(!failed, label.c_str());
            if (!failed) {
                CHECK_MSG(env.seq == FieldU64(v, "seq"), label.c_str());
                CHECK_MSG(env.generation == FieldU64(v, "generation"), label.c_str());
                CHECK_MSG(env.pts_ns == FieldU64(v, "pts_ns"), label.c_str());
                CHECK_MSG(env.duration_ns == FieldU64(v, "duration_ns"), label.c_str());
                CHECK_MSG(env.graph_version == FieldU64(v, "graph_version"), label.c_str());
                CHECK_MSG(env.width == FieldU64(v, "width"), label.c_str());
                CHECK_MSG(env.height == FieldU64(v, "height"), label.c_str());
                CHECK_MSG(env.payload_len == FieldU64(v, "payload_len"), label.c_str());
                const auto fit = v.fields.find("format");
                const uint16_t fmt =
                    fit != v.fields.end() && fit->second == "Nv12"
                        ? shutu_ipc::kPixelFormatNv12
                        : shutu_ipc::kPixelFormatBgra;
                CHECK_MSG(env.pixel_format == fmt, label.c_str());
            }
        } else {
            const std::string label = "envelope ERROR " + v.name + " (want " +
                                      v.expect_kind + ")";
            CHECK_MSG(failed, label.c_str());
            if (failed) {
                CHECK_MSG(std::strcmp(shutu_ipc::EnvelopeErrName(err),
                                      v.expect_kind.c_str()) == 0,
                          label.c_str());
            }
        }
    }
}

static void RunControlGolden(const std::vector<Vector>& vs) {
    for (const Vector& v : vs) {
        const std::string label = "control " + v.name;
        shutu_ipc::Record rec{};
        shutu_ipc::ControlErr err = shutu_ipc::ControlErr::None;
        const bool failed = shutu_ipc::DecodeRecord(v.bytes.data(), v.bytes.size(),
                                                    &rec, &err);
        if (v.is_valid) {
            CHECK_MSG(!failed, label.c_str());
            if (failed) continue;
            const auto fit = v.fields.find("kind");
            if (fit != v.fields.end()) {
                if (fit->second == "FRAME") {
                    CHECK_MSG(rec.kind == shutu_ipc::Kind::Frame, label.c_str());
                    CHECK_MSG(rec.envelope.seq == FieldU64(v, "seq"), label.c_str());
                    CHECK_MSG(rec.envelope.generation == FieldU64(v, "generation"), label.c_str());
                    CHECK_MSG(rec.envelope.width == FieldU64(v, "width"), label.c_str());
                    CHECK_MSG(rec.envelope.height == FieldU64(v, "height"), label.c_str());
                    CHECK_MSG(rec.frame_payload_len == FieldU64(v, "payload_len"), label.c_str());
                    CHECK_MSG((size_t)v.bytes.size() == FieldU64(v, "body_len") + 8, label.c_str());
                } else if (fit->second == "HELLO") {
                    CHECK_MSG(rec.kind == shutu_ipc::Kind::Hello, label.c_str());
                    CHECK_MSG(rec.hello.client_pid == FieldU64(v, "client_pid"), label.c_str());
                    CHECK_MSG(rec.hello.session_id == FieldU64(v, "session_id"), label.c_str());
                    CHECK_MSG(rec.hello.client_nonce == FieldU64(v, "client_nonce"), label.c_str());
                    CHECK_MSG(rec.hello.track_id == FieldU64(v, "track_id"), label.c_str());
                } else if (fit->second == "HEARTBEAT") {
                    CHECK_MSG(rec.kind == shutu_ipc::Kind::Heartbeat, label.c_str());
                    CHECK_MSG(rec.heartbeat.counter == FieldU64(v, "counter"), label.c_str());
                } else if (fit->second == "SHUTDOWN") {
                    CHECK_MSG(rec.kind == shutu_ipc::Kind::Shutdown, label.c_str());
                } else if (fit->second == "ERROR") {
                    CHECK_MSG(rec.kind == shutu_ipc::Kind::Error, label.c_str());
                    const auto cit = v.fields.find("error_code");
                    if (cit != v.fields.end()) {
                        CHECK_MSG(std::strcmp(shutu_ipc::ErrCodeName(rec.error_code),
                                              cit->second.c_str()) == 0,
                                  label.c_str());
                    }
                }
            }
            // Encoder round-trip for the three client-produced messages.
            if (rec.kind == shutu_ipc::Kind::Hello) {
                shutu_ipc::HelloMsg h;
                h.proto_ver = shutu_ipc::kProtocolVersion;
                h.client_pid = rec.hello.client_pid;
                h.session_id = rec.hello.session_id;
                h.client_nonce = rec.hello.client_nonce;
                h.track_id = rec.hello.track_id;
                uint8_t buf[64];
                size_t written = 0;
                CHECK_MSG(shutu_ipc::EncodeHello(h, buf, sizeof(buf), &written), label.c_str());
                CHECK_MSG(written == v.bytes.size(), label.c_str());
                CHECK_MSG(std::memcmp(buf, v.bytes.data(), written) == 0, label.c_str());
            }
        } else {
            const std::string elabel = "control ERROR " + v.name + " (want " +
                                       v.expect_kind + ")";
            CHECK_MSG(failed, elabel.c_str());
            if (failed) {
                CHECK_MSG(std::strcmp(shutu_ipc::ControlErrName(err),
                                      v.expect_kind.c_str()) == 0,
                          elabel.c_str());
            }
        }
    }
}

// test_core.cpp -- ClientCore unit tests (handshake/replay/degradation/timers).
void TestClientCore();

// test_perf.cpp -- M1-T6 perf instrumentation tests (stage split, stress,
// percentiles, trace gating).
void TestPerf();

int main(int argc, char** argv) {
    if (argc < 2) {
        std::printf("usage: %s <golden_dir>\n", argv[0]);
        return 100;
    }
    std::vector<Vector> env_vs, ctl_vs;
    const std::string dir = argv[1];
    if (!ParseGolden(dir + "\\frame_envelope_v1.txt", &env_vs)) {
        std::printf("FAILED to parse envelope golden\n");
        return 101;
    }
    if (!ParseGolden(dir + "\\control_v01.txt", &ctl_vs)) {
        std::printf("FAILED to parse control golden\n");
        return 101;
    }
    std::printf("golden vectors: envelope=%zu control=%zu\n", env_vs.size(), ctl_vs.size());
    RunEnvelopeGolden(env_vs);
    RunControlGolden(ctl_vs);
    TestClientCore();
    TestPerf();
    std::printf("checks=%d failures=%d\n", g_checks, g_failures);
    return g_failures == 0 ? 0 : 1;
}
