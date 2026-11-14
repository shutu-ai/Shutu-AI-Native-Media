#!/usr/bin/env bash
# perf_run_r.sh — ADR-013 选项乙复评执行器（docs/tasks/M1_T4_PERF_PLAN.md v1.1.1 §4.5）。
#
# 用法（Git Bash，仓库根目录）：
#   bash tools/perf_run_r.sh <RUN_DIR>
#   RUN_DIR = artifacts/G1/<run-id>（perf_raw/ 子目录存原始 JSON）
#
# 行为（判定不在脚本内——数值人工比对阈值写入 perf.json 与 decision.md）：
#   1. 构建 release 判定面（debug 不复测，TH-12 口径）；
#   2. 短轮矩阵：四组合 × 3 独立轮 × 240 帧 @30fps + skip 60（方法同 v1.0，
#      可逐项复核原始结果）；全载荷逐字节校验 + 几何/pts 核验；
#   3. 场景复归：S-RECONNECT / S-BACKPRESSURE（TH-09/10 原判据，Release）；
#   4. 长时稳定窗口（TH-13）：C1 30min；C2/C3/C4 各 10min；
#   5. 环境元数据（OS Build / CPU / GST / rustc / git commit / 方法版本）
#      写入 RUN_DIR/environment.json。

set -euo pipefail
cd "$(dirname "$0")/.."

RUN_DIR="${1:?usage: perf_run_r.sh <run-dir>}"
OUT="${RUN_DIR}/perf_raw"
mkdir -p "${OUT}"
export PATH="/c/gstreamer/1.0/msvc_x86_64/bin:${PATH}"

echo "== 构建 release =="
cargo build --release -p device-bridge --bin pipe-server --bin pipe-client \
  2>&1 | tee "${RUN_DIR}/build_r.log" | tail -1
BIN="target/release"

# —— 环境元数据 ——
OS_VER="$(cmd //c ver | tr -d '\r' | sed 's/^ *//')"
CPU_NAME="$(cmd //c 'reg query HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0 /v ProcessorNameString' \
  | tr -d '\r' | grep ProcessorNameString | sed 's/.*REG_SZ *//')"
GST_VER="$(gst-inspect-1.0 --version 2>/dev/null | head -1 || echo 'gst-inspect 不可用')"
RUSTC_VER="$(rustc --version)"
GIT_COMMIT="$(git rev-parse HEAD)"
cat > "${RUN_DIR}/environment.json" <<EOF
{
  "run_id": "$(basename "${RUN_DIR}")",
  "timestamp": "$(date -Iseconds)",
  "os_version": "${OS_VER}",
  "cpu": "${CPU_NAME}",
  "gstreamer": "${GST_VER}",
  "rustc": "${RUSTC_VER}",
  "git_commit": "${GIT_COMMIT}",
  "plan": "docs/tasks/M1_T4_PERF_PLAN.md v1.1.1（ADR-013 选项乙复评；阈值先于测量提交 dc36973，方法修正 ba2b70d）",
  "method": {
    "build": "release（判定面；debug 不复测）",
    "short_rounds": "4 组合 × 3 轮 × 240 帧 @30fps，skip-first 60（同 v1.0）",
    "long_windows": "C1 54000 帧（30min）；C2/C3/C4 各 18000 帧（10min），skip-first 150",
    "latency": "arrival_qpc - pts_qpc（两端同钟；取点同 v1.0）",
    "stages": "段1 生成填充 / 段2 编码入队 / 段3s 服务端写 / 段3c 体读取窗口 / 段4 分配解码 / 段5 图案校验 / 段6 回调投递（v1.1.1 §4.4）",
    "payload_pattern": "(seq & 0xFF) 逐字节全载荷校验"
  }
}
EOF

COMBOS=(
  "C1 nv12 1280 720 1382400"
  "C2 nv12 1920 1080 3110400"
  "C3 bgra 1280 720 3686400"
  "C4 bgra 1920 1080 8294400"
)

run_combo() {
  local TAG="$1" CID="$2" FMT="$3" W="$4" H="$5" BYTES="$6" FRAMES="$7" SKIP="$8" CSEC="$9"
  local NAME="shutu-perf-r-${TAG}-${CID}"
  "${BIN}/pipe-server.exe" --name "${NAME}" --frames "${FRAMES}" --fps 30 --size "${BYTES}" \
    --format "${FMT}" --width "${W}" --height "${H}" \
    > "${OUT}/${TAG}_${CID}_server.json" 2> "${OUT}/${TAG}_${CID}_server.err" &
  local SRV=$!
  sleep 1
  "${BIN}/pipe-client.exe" --name "${NAME}" --expect-image pipe-server.exe \
    --seconds "${CSEC}" --hb-ms 200 --expect-frames "${FRAMES}" --skip-first "${SKIP}" \
    --expect-format "${FMT}" --expect-width "${W}" --expect-height "${H}" \
    > "${OUT}/${TAG}_${CID}_client.json" 2> "${OUT}/${TAG}_${CID}_client.err"
  wait "${SRV}"
  echo "  ${TAG} ${CID}: client=$(head -c 160 "${OUT}/${TAG}_${CID}_client.json")"
}

echo "== 短轮矩阵（4 组合 × 3 轮，Release，240 帧 / skip 60）=="
for ROUND in 1 2 3; do
  for C in "${COMBOS[@]}"; do
    read -r CID FMT W H BYTES <<<"${C}"
    run_combo "r${ROUND}" "${CID}" "${FMT}" "${W}" "${H}" "${BYTES}" 240 60 30
  done
done

echo "== 场景复归（TH-09/10，Release）=="
cargo test --release -p device-bridge --test perf_scenarios 2>&1 \
  | tee "${OUT}/scenarios_release.log" | tail -3

echo "== 长时稳定窗口（TH-13：C1 30min；C2/C3/C4 各 10min）=="
LONG=(
  "C1 nv12 1280 720 1382400 54000 150 2100"
  "C2 nv12 1920 1080 3110400 18000 150 800"
  "C3 bgra 1280 720 3686400 18000 150 800"
  "C4 bgra 1920 1080 8294400 18000 150 800"
)
for C in "${LONG[@]}"; do
  read -r CID FMT W H BYTES FRAMES SKIP CSEC <<<"${C}"
  run_combo "long" "${CID}" "${FMT}" "${W}" "${H}" "${BYTES}" "${FRAMES}" "${SKIP}" "${CSEC}"
done

echo "== 完成：${OUT} =="
