#!/usr/bin/env bash
# perf_run.sh — M1-T4 P1-3 性能矩阵执行器（docs/tasks/M1_T4_PERF_PLAN.md TH-01~TH-08）。
#
# 用法（Git Bash，仓库根目录）：
#   bash tools/perf_run.sh [RUN_ID]
#
# 行为：
#   1. 构建 debug + release 双模式 pipe-server/pipe-client；
#   2. 四组合（C1~C4）× 两模式各跑一轮：--frames 240 --fps 30，
#      客户端 --skip-first 60（180 帧采样窗）+ 全载荷/几何/pts 核验；
#   3. 每轮服务端/客户端 JSON 落盘 artifacts/m1/<RUN_ID>/；
#   4. Release 模式下追加执行 S-RECONNECT / S-BACKPRESSURE 场景测试（TH-09/10）；
#   5. 记录环境元数据（OS Build / CPU / GST 版本 / 构建模式）到 environment.json。
# 判定：不在此脚本内做 GO/HOLD 判定——数值与 M1_T4_PERF_PLAN.md 阈值的人工比对
# 结果写入该 run 的 perf.json 与 decision.md（避免脚本内隐式标准）。

set -euo pipefail
cd "$(dirname "$0")/.."

RUN_ID="${1:-m1-t4-perf-$(date +%Y%m%d-%H%M%S)}"
OUT="artifacts/m1/${RUN_ID}"
mkdir -p "${OUT}"

export PATH="/c/gstreamer/1.0/msvc_x86_64/bin:${PATH}"

echo "== 构建 debug =="
cargo build -p device-bridge --bin pipe-server --bin pipe-client
echo "== 构建 release =="
cargo build -p device-bridge --release --bin pipe-server --bin pipe-client

# —— 环境元数据 ——
OS_VER="$(cmd //c ver | tr -d '\r' | sed 's/^ *//')"
CPU_NAME="$(cmd //c 'reg query HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0 /v ProcessorNameString' \
  | tr -d '\r' | grep ProcessorNameString | sed 's/.*REG_SZ *//')"
GST_VER="$(gst-inspect-1.0 --version 2>/dev/null | head -1 || echo 'gst-inspect 不可用')"
cat > "${OUT}/environment.json" <<EOF
{
  "run_id": "${RUN_ID}",
  "timestamp": "$(date -Iseconds)",
  "os_version": "${OS_VER}",
  "cpu": "${CPU_NAME}",
  "gstreamer": "${GST_VER}",
  "plan": "docs/tasks/M1_T4_PERF_PLAN.md",
  "method": {
    "frames": 240,
    "fps": 30,
    "skip_first": 60,
    "window_frames": 180,
    "latency": "arrival_qpc - pts_qpc（两端同钟）",
    "payload_pattern": "(seq & 0xFF) 逐字节全载荷校验"
  }
}
EOF

# —— 四组合（编号 格式 宽 高 payload 字节 理论 MB/s）——
COMBOS=(
  "C1 nv12 1280 720 1382400 41.5"
  "C2 nv12 1920 1080 3110400 93.3"
  "C3 bgra 1280 720 3686400 110.6"
  "C4 bgra 1920 1080 8294400 248.8"
)
MODES=(debug release)

for MODE in "${MODES[@]}"; do
  if [ "${MODE}" = "release" ]; then BIN="target/release"; else BIN="target/debug"; fi
  echo "== 矩阵 mode=${MODE} =="
  for C in "${COMBOS[@]}"; do
    read -r CID FMT W H BYTES THEORY <<<"${C}"
    NAME='\\.\pipe\shutu-perf-'"${RUN_ID}-${MODE}-${CID}"
    echo "  ${CID}: ${FMT} ${W}x${H} payload=${BYTES}B（理论 ${THEORY} MB/s）"
    # 并发启动：服务端后台等会话，客户端前台连接（连接重试 5s 覆盖启动窗口）
    "${BIN}/pipe-server.exe" \
      --name "${NAME}" --frames 240 --fps 30 --size "${BYTES}" \
      --format "${FMT}" --width "${W}" --height "${H}" \
      > "${OUT}/${MODE}_${CID}_server.json" &
    SRV_PID=$!
    "${BIN}/pipe-client.exe" \
      --name "${NAME}" --expect-image pipe-server.exe \
      --seconds 30 --hb-ms 200 \
      --expect-frames 240 --skip-first 60 \
      --expect-format "${FMT}" --expect-width "${W}" --expect-height "${H}" \
      > "${OUT}/${MODE}_${CID}_client.json"
    wait "${SRV_PID}"
    echo "    server: $(cat "${OUT}/${MODE}_${CID}_server.json")"
    echo "    client: $(cat "${OUT}/${MODE}_${CID}_client.json")"
  done
done

# —— Release 场景测试（TH-09 S-RECONNECT / TH-10 S-BACKPRESSURE）——
echo "== 场景测试（release，TH-09/TH-10）=="
cargo test --release -p device-bridge --test perf_scenarios 2>&1 \
  | tee "${OUT}/scenarios_release.log" | tail -4

echo "== 完成：产物目录 ${OUT} =="
