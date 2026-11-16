#!/usr/bin/env bash
# M1-T5 channel-level integration (M1_TASKS field 7):
#   C++ IpcFrameInput (ShutuIpcInteg.exe) against the REAL Rust pipe-server
#   (target/release/pipe-server.exe) over the control-v0.1 named pipe.
#   NO Mock — this is the "通道级集成验证不得以 Mock 替代" evidence.
#
# Scenarios:
#   S1 serve     : server streams 150 NV12 640x480@30 frames; harness must
#                  receive >= 100 frames with zero corrupt records.
#   S2 reconnect : server1 (generation 1) is hard-killed mid-stream
#                  (taskkill/kill -9 — abrupt drop, NO graceful SHUTDOWN:
#                  the resident client stops on SHUTDOWN per client.rs
#                  semantics); server2 restarts with --generation 2; the
#                  harness must observe disconnect -> Degraded -> reconnect
#                  -> Live and >= 30 post-reconnect frames (anchor preserved,
#                  old-generation replays land as invalid, not delivered).
#
# Usage: bash tools/run_m1t5_integ.sh [RUN_DIR]
#   RUN_DIR defaults to artifacts/G1/G1-20261115-151457-d414/integ
# Outputs: <RUN_DIR>/s1_server.json s1_integ.json s2_server1.json
#          s2_server2.json s2_integ.json (+ .err for each)
# Exit 0 iff both harness JSON lines report ok:true.

set -u

REPO="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${REPO}/target/release"
INTEG="${REPO}/platforms/windows/virtual-camera/shutu-integ/out/Release/ShutuIpcInteg.exe"
RUN_DIR="${1:-${REPO}/artifacts/G1/G1-20261115-151457-d414/integ}"
mkdir -p "${RUN_DIR}"

NAME_W="640"; NAME_H="480"; FMT="nv12"; BYTES=460800   # 640*480*3/2

echo "== cargo build pipe-server (release, idempotent) =="
cargo build --release -p device-bridge --bin pipe-server 2>&1 | tail -2
if [ ! -f "${BIN}/pipe-server.exe" ]; then
  echo "FATAL: pipe-server.exe not built" >&2
  exit 2
fi
if [ ! -f "${INTEG}" ]; then
  echo "FATAL: ShutuIpcInteg.exe missing; run build-shutu-ipc.ps1 first" >&2
  exit 2
fi

fail=0

# ---------------- S1: serve ----------------
echo "== S1 serve: 150 frames nv12 640x480@30, expect >= 100 =="
NAME="shutu-m1t5-s1"
"${BIN}/pipe-server.exe" --name "${NAME}" --frames 150 --fps 30 \
  --size "${BYTES}" --format "${FMT}" --width "${NAME_W}" --height "${NAME_H}" \
  > "${RUN_DIR}/s1_server.json" 2> "${RUN_DIR}/s1_server.err" &
SRV=$!
sleep 0.5
"${INTEG}" --pipe "\\\\.\\pipe\\${NAME}" --image pipe-server.exe \
  --expect-frames 100 --timeout-sec 30 \
  > "${RUN_DIR}/s1_integ.json" 2> "${RUN_DIR}/s1_integ.err"
INTEG_RC=$?
wait "${SRV}" || true
echo "  S1 integ(rc=${INTEG_RC}): $(head -c 200 "${RUN_DIR}/s1_integ.json")"
[ "${INTEG_RC}" -eq 0 ] || fail=1

# ---------------- S2: crash + restart with generation advance ----------------
echo "== S2 reconnect: kill -9 server1(g1) mid-stream; server2(g2) restart =="
NAME="shutu-m1t5-s2"
"${BIN}/pipe-server.exe" --name "${NAME}" --frames 600 --fps 30 \
  --size "${BYTES}" --format "${FMT}" --width "${NAME_W}" --height "${NAME_H}" \
  > "${RUN_DIR}/s2_server1.json" 2> "${RUN_DIR}/s2_server1.err" &
SRV1=$!
sleep 0.5
"${INTEG}" --pipe "\\\\.\\pipe\\${NAME}" --image pipe-server.exe \
  --expect-frames 40 --expect-reconnects 1 --post-reconnect-min 30 \
  --timeout-sec 45 \
  > "${RUN_DIR}/s2_integ.json" 2> "${RUN_DIR}/s2_integ.err" &
INTEG_PID=$!
sleep 2.0   # client connected, ~45 frames in
kill -9 "${SRV1}" 2>/dev/null || true
wait "${SRV1}" 2>/dev/null || true
echo "  server1 hard-killed at t+2.0s; starting server2 (--generation 2)"
"${BIN}/pipe-server.exe" --name "${NAME}" --frames 300 --fps 30 \
  --size "${BYTES}" --format "${FMT}" --width "${NAME_W}" --height "${NAME_H}" \
  --generation 2 \
  > "${RUN_DIR}/s2_server2.json" 2> "${RUN_DIR}/s2_server2.err" &
SRV2=$!
wait "${INTEG_PID}"
INTEG_RC=$?
kill -9 "${SRV2}" 2>/dev/null || true
wait "${SRV2}" 2>/dev/null || true
echo "  S2 integ(rc=${INTEG_RC}): $(head -c 240 "${RUN_DIR}/s2_integ.json")"
[ "${INTEG_RC}" -eq 0 ] || fail=1

if [ "${fail}" -eq 0 ]; then
  echo "== M1-T5 channel integration: PASS (S1 + S2) =="
else
  echo "== M1-T5 channel integration: FAIL (see ${RUN_DIR}) =="
fi
exit "${fail}"
