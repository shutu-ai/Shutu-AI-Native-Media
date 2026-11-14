#!/usr/bin/env python3
"""perf_analyze_r.py — ADR-013 选项乙复评机械判定（PERF_PLAN v1.1.1 §4.3/§4.6）。

用法: python tools/perf_analyze_r.py <RUN_DIR>
读 RUN_DIR/perf_raw/{tag}_{CID}_{client,server}.json，输出:
  - stdout: 逐轮/长窗判定表
  - RUN_DIR/perf_raw/analysis.json: 机器可读判定汇总（供 perf.json 引用）

阈值全部机械引用预注册编号（dc36973 先于测量提交）；本脚本不含任何
可调参数——测量后不得修改阈值（PERF_PLAN §4.5-7）。
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

# ---- 预注册常量（PERF_PLAN §3 / §4.2 / §4.3；禁止运行时修改）----

COMBOS = {
    "C1": {"fmt": "nv12", "w": 1280, "h": 720, "bytes": 1382400, "tier": "G1"},
    "C2": {"fmt": "nv12", "w": 1920, "h": 1080, "bytes": 3110400, "tier": "EXT"},
    "C3": {"fmt": "bgra", "w": 1280, "h": 720, "bytes": 3686400, "tier": "EXT"},
    "C4": {"fmt": "bgra", "w": 1920, "h": 1080, "bytes": 8294400, "tier": "EXT"},
}
# TH-06：窗口吞吐 ≥ 理论速率 × 0.95（十进制 MB/s）
TH06_FLOOR_MB_S = {"C1": 39.4, "C2": 88.6, "C3": 105.1, "C4": 236.4}
# TH-08R（G1 必需，C1）/ TH-08E（扩展，C2/C3/C4）：p50/p95/p99 ms
TH08R = {"p50": 5.0, "p95": 15.0, "p99": 33.3}
TH08E = {"p50": 18.75, "p95": 37.5, "p99": 33.3}
FPS_FLOOR = 29.7          # TH-07 与 TH-13-③
MEM_HEADROOM = 2.0        # TH-13-⑤：长窗峰值 ≤ 短轮峰值 × 2
DRIFT_MAX = 0.25          # TH-13-⑥：q1→q4 p50 漂移 ≤ +25%
MIB_TO_MB = 1.048576      # 客户端 throughput_mb_s 实为 MiB/s（÷1MiB）——换算十进制


def load(run: Path, tag: str, cid: str, side: str) -> dict:
    p = run / "perf_raw" / f"{tag}_{cid}_{side}.json"
    return json.loads(p.read_text(encoding="utf-8"))


def th0105(client: dict, server: dict, frames: int) -> dict:
    """TH-01~05 完整性硬条件（§3.1 原值）。"""
    pushed = frames  # 服务端推送循环 1..=frames 全部成功否则进程报错退出
    return {
        "TH01_corrupt_zero": client["corrupt_total"] == 0,
        "TH02_invalid_zero": client["invalid_total"] == 0,
        "TH03_geo_zero": client["geo_invalid"] == 0,
        "TH04_pts_regress_zero": client["pts_regress"] == 0,
        "TH05_received_eq_pushed": client["received_total"] == pushed,
        "TH05_dropped_zero": server["dropped_total"] == 0,
    }


def th0608(client: dict, cid: str) -> dict:
    """TH-06/07 + TH-08R/E（§3.2 / §4.3）。"""
    spec = COMBOS[cid]
    thr = client["throughput_mb_s"] * MIB_TO_MB  # MiB/s → 十进制 MB/s
    lim = TH08R if spec["tier"] == "G1" else TH08E
    return {
        "TH06_throughput": {
            "decimal_mb_s": round(thr, 2),
            "floor": TH06_FLOOR_MB_S[cid],
            "pass": thr >= TH06_FLOOR_MB_S[cid],
        },
        "TH07_fps": {
            "value": round(client["consumer_fps"], 2),
            "floor": FPS_FLOOR,
            "pass": client["consumer_fps"] >= FPS_FLOOR,
        },
        "TH08": {
            "kind": "TH-08R" if spec["tier"] == "G1" else "TH-08E",
            "p50": round(client["latency_ms_p50"], 3),
            "p95": round(client["latency_ms_p95"], 3),
            "p99": round(client["latency_ms_p99"], 3),
            "pass": (
                client["latency_ms_p50"] <= lim["p50"]
                and client["latency_ms_p95"] <= lim["p95"]
                and client["latency_ms_p99"] <= lim["p99"]
            ),
        },
    }


def th14(client: dict) -> dict:
    """TH-14 机械勾稽断言（§4.3；③④仅落档）。

    ①比对基准 = 投递帧数（received_total；v1.1.2 勘误——原「采样窗口帧数」
    与 §4.4/插桩实现「仅对投递帧记录」不一致；预热帧计入样本属既定口径）。
    """
    return {
        "T14_1_stage_n_eq_delivered": {
            "stage_samples": client["stage_samples"],
            "received_total": client["received_total"],
            "window_frames": client["window_frames"],  # 仅展示——预热帧不入窗口
            "pass": client["stage_samples"] == client["received_total"],
        },
        "T14_2_subset": {
            "p50_3c_plus_4": round(client["stage_read_ms_p50"] + client["stage_decode_ms_p50"], 3),
            "p50_e2e": round(client["latency_ms_p50"], 3),
            "pass": (client["stage_read_ms_p50"] + client["stage_decode_ms_p50"])
            <= client["latency_ms_p50"],
        },
        "T14_3_attribution": {  # 仅记录：V4 transfer-bound 复核
            "client_3c_plus_4_p50": round(client["stage_read_ms_p50"] + client["stage_decode_ms_p50"], 3),
            "stage_cb_p50": round(client["stage_cb_ms_p50"], 3),
            "verify_p50": round(client["verify_ms_p50"], 3),
        },
        "T14_4_record_only": True,
        "pass": client["stage_samples"] == client["received_total"]
        and (client["stage_read_ms_p50"] + client["stage_decode_ms_p50"]) <= client["latency_ms_p50"],
    }


def analyze_short(run: Path, tag: str, cid: str, frames: int = 240) -> dict:
    client, server = load(run, tag, cid, "client"), load(run, tag, cid, "server")
    return {
        "tag": tag,
        "integrity": th0105(client, server, frames),
        "transport": th0608(client, cid),
        "th14": th14(client),
        "raw": {"client": client, "server": server},
    }


def analyze_long(run: Path, cid: str, short_rounds: list[dict]) -> dict:
    """TH-13 六判据（§4.3）。"""
    frames = 54000 if cid == "C1" else 18000
    client, server = load(run, "long", cid, "client"), load(run, "long", cid, "server")
    integ = th0105(client, server, frames)
    q1, q4 = client["latency_ms_p50_q1"], client["latency_ms_p50_q4"]
    drift = (q4 - q1) / q1 if q1 > 0 else float("inf")
    lim = TH08R if COMBOS[cid]["tier"] == "G1" else TH08E
    # ⑤：同侧进程对比——长窗峰值 vs 三短轮峰值的最大值（短轮峰值取观测上界）
    short_srv_peak = max(r["raw"]["server"]["peak_working_set_mb"] for r in short_rounds)
    short_cli_peak = max(r["raw"]["client"]["peak_working_set_mb"] for r in short_rounds)
    p95_floor = lim["p95"]
    th13 = {
        "c1_criterion": "①TH-01~05 零违例",
        "c1_integrity": integ,
        "c2_dropped": {"value": server["dropped_total"], "pass": server["dropped_total"] == 0},
        "c3_fps": {
            "value": round(client["consumer_fps"], 2),
            "floor": FPS_FLOOR,
            "pass": client["consumer_fps"] >= FPS_FLOOR,
        },
        "c4_tail": {
            "p99": round(client["latency_ms_p99"], 3),
            "p99_floor": 33.3,
            "p95": round(client["latency_ms_p95"], 3),
            "p95_floor": p95_floor,
            "pass": client["latency_ms_p99"] <= 33.3 and client["latency_ms_p95"] <= p95_floor,
        },
        "c5_memory": {
            "server_long_peak_mb": round(server["peak_working_set_mb"], 1),
            "server_short_peak_mb": round(short_srv_peak, 1),
            "client_long_peak_mb": round(client["peak_working_set_mb"], 1),
            "client_short_peak_mb": round(short_cli_peak, 1),
            "pass": server["peak_working_set_mb"] <= short_srv_peak * MEM_HEADROOM
            and client["peak_working_set_mb"] <= short_cli_peak * MEM_HEADROOM,
        },
        "c6_drift": {
            "q1_p50": round(q1, 3),
            "q4_p50": round(q4, 3),
            "drift_pct": round(drift * 100, 2),
            "max_pct": DRIFT_MAX * 100,
            "pass": drift <= DRIFT_MAX,
        },
        "th14": th14(client),
        "raw": {"client": client, "server": server},
    }
    th13["pass"] = (
        all(integ.values())
        and th13["c2_dropped"]["pass"]
        and th13["c3_fps"]["pass"]
        and th13["c4_tail"]["pass"]
        and th13["c5_memory"]["pass"]
        and th13["c6_drift"]["pass"]
        and th13["th14"]["pass"]
    )
    return th13


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    run = Path(sys.argv[1])
    report: dict = {"short": {}, "long": {}, "scenarios": None}
    ok = True
    for cid in COMBOS:
        rounds = [analyze_short(run, f"r{i}", cid) for i in (1, 2, 3)]
        # 轮间偏差（§4.5-5：各组合 3 轮 p50/p95 极差）
        p50s = [r["transport"]["TH08"]["p50"] for r in rounds]
        p95s = [r["transport"]["TH08"]["p95"] for r in rounds]
        spread = {"p50_range": round(max(p50s) - min(p50s), 3), "p95_range": round(max(p95s) - min(p95s), 3)}
        short_pass = all(
            all(r["integrity"].values())
            and r["transport"]["TH06_throughput"]["pass"]
            and r["transport"]["TH07_fps"]["pass"]
            and r["transport"]["TH08"]["pass"]
            and r["th14"]["pass"]
            for r in rounds
        )
        report["short"][cid] = {"rounds": rounds, "spread": spread, "pass": short_pass}
        report["long"][cid] = analyze_long(run, cid, rounds)
        ok = ok and short_pass and report["long"][cid]["pass"]
        print(f"[{cid}] short={'PASS' if short_pass else 'FAIL'} spread={spread} long={'PASS' if report['long'][cid]['pass'] else 'FAIL'}")
        for i, r in enumerate(rounds, 1):
            t = r["transport"]
            print(f"  r{i}: p50={t['TH08']['p50']} p95={t['TH08']['p95']} p99={t['TH08']['p99']} "
                  f"thr={t['TH06_throughput']['decimal_mb_s']}MB/s fps={t['TH07_fps']['value']} "
                  f"3c+4={r['th14']['T14_2_subset']['p50_3c_plus_4']}ms")
        lg = report["long"][cid]
        print(f"  long: fps={lg['c3_fps']['value']} p95={lg['c4_tail']['p95']} p99={lg['c4_tail']['p99']} "
              f"drift={lg['c6_drift']['drift_pct']}% mem srv={lg['c5_memory']['server_long_peak_mb']}/{lg['c5_memory']['server_short_peak_mb']}MB "
              f"cli={lg['c5_memory']['client_long_peak_mb']}/{lg['c5_memory']['client_short_peak_mb']}MB dropped={lg['c2_dropped']['value']}")

    scen_log = run / "perf_raw" / "scenarios_release.log"
    if scen_log.exists():
        text = scen_log.read_text(encoding="utf-8", errors="replace")
        report["scenarios"] = {"log": "perf_raw/scenarios_release.log", "ok": "test result: ok" in text}
        ok = ok and report["scenarios"]["ok"]
        print(f"[scenarios] {'PASS' if report['scenarios']['ok'] else 'FAIL'} (TH-09/10 Release)")

    (run / "perf_raw" / "analysis.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(f"OVERALL={'PASS' if ok else 'FAIL'}  → {run / 'perf_raw' / 'analysis.json'}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
