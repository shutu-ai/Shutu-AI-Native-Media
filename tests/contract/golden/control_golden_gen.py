#!/usr/bin/env python3
"""control-v0.1 golden vector generator (M1-T4).

Pure-Python independent derivation (struct.pack, LE) - zero shared code with
the Rust implementation (runtime/device-bridge/src/control.rs), mirroring the
M1-T3 frame-envelope provenance discipline.

Layout authority: contracts/ipc/control-v0.1.md sections 1-4.

Run:  python control_golden_gen.py > control_v01.txt
"""
from __future__ import annotations

import struct
import sys

# --- constants (contract section 2/3) -----------------------------------------
KIND_FRAME = 0x0001
KIND_HELLO = 0x0101
KIND_HELLO_ACK = 0x0102
KIND_CONFIRM = 0x0103
KIND_HEARTBEAT = 0x0104
KIND_FORMAT_ANNOUNCE = 0x0105
KIND_HEALTH = 0x0106
KIND_SHUTDOWN = 0x0107
KIND_ERROR = 0x0108

MAX_CONTROL_BODY = 4096
MAX_FRAME_PAYLOAD = 32 * 1024 * 1024

ERR_BAD_VERSION = 0x0001_0001

CHALLENGE = bytes(range(32))  # deterministic test challenge
CLIENT_NONCE = 0x12345678


def rec(body: bytes, kind: int, ver: int = 1, body_len_override: int | None = None) -> bytes:
    """8-byte record header + body; override only for negative length cases."""
    blen = len(body) if body_len_override is None else body_len_override
    return struct.pack("<IHH", blen, kind, ver) + body


def bgra_micro_envelope() -> bytes:
    """4x4 BGRA minimal-valid envelope header (96B), mirroring framebuffer tests.

    Layout (frame-envelope v1): magic 0-4, ver 4-6, flags 6-8, hdr_size 8-12,
    payload_len 12-16, seq 16-24, generation 24-32, pts 32-40, duration 40-48,
    format 48-50, plane_count 50-52, w 52-54, h 54-56, graph_ver 56-64,
    plane table 64-96 (4 x (u32 stride, u32 offset)).
    """
    return struct.pack(
        "<4sHHIIQQQQHHHHQ",
        b"SVFE",  # magic
        1,  # header version
        0,  # flags
        96,  # header size
        64,  # payload_len
        1,  # seq
        1,  # generation
        33_333_333,  # pts_ns
        33_333_333,  # duration_ns
        2,  # pixel format BGRA
        1,  # plane count
        4,  # width
        4,  # height
        1,  # graph version
    ) + struct.pack("<IIIIIIII", 16, 0, 0, 0, 0, 0, 0, 0)  # plane table: stride16/offset0 + zero slots


def vectors() -> list[str]:
    out: list[str] = []
    add = out.append

    def emit(name: str, data: bytes, fields: str | None, error: str | None = None) -> None:
        add(f"ERROR {name} {error}" if error else f"VALID {name}")
        for i in range(0, len(data), 64):
            add("HEX " + data[i : i + 64].hex().upper())
        if fields:
            add("FIELDS " + fields)
        add("END")
        add("")

    # --- VALID: control canonical -------------------------------------------------
    hello = struct.pack("<HHIQQII", 1, 0, 4242, 7, CLIENT_NONCE, 1, 0)
    emit("hello_canonical", rec(hello, KIND_HELLO),
         f"kind=HELLO,proto_ver=1,client_pid=4242,session_id=7,client_nonce={CLIENT_NONCE},track_id=1")

    hello_ack = struct.pack("<HHIQ32s", 1, 0, 8123, 0x5A5A5A5A, CHALLENGE)
    emit("hello_ack_canonical", rec(hello_ack, KIND_HELLO_ACK),
         f"kind=HELLO_ACK,server_pid=8123,challenge={CHALLENGE.hex().upper()}")

    confirm = struct.pack("<Q32sII", CLIENT_NONCE, CHALLENGE, 0, 0)
    emit("handshake_confirm_canonical", rec(confirm, KIND_CONFIRM),
         f"kind=HANDSHAKE_CONFIRM,client_nonce={CLIENT_NONCE},challenge_echo={CHALLENGE.hex().upper()}")

    heartbeat = struct.pack("<QII", 3, 0, 0)
    emit("heartbeat_canonical", rec(heartbeat, KIND_HEARTBEAT), "kind=HEARTBEAT,counter=3")

    fmt_announce = struct.pack("<HHHHIQIII", 1, 1280, 720, 0, 30_000, 1, 1_382_400, 0, 0)
    emit("format_announce_nv12_720p30", rec(fmt_announce, KIND_FORMAT_ANNOUNCE),
         "kind=FORMAT_ANNOUNCE,pixel_format=Nv12,width=1280,height=720,fps_milli=30000,graph_version=1,max_frame_bytes=1382400")

    health = struct.pack("<HHIQQQ", 1, 0, 2, 5, 42, 65_000)
    emit("health_serving", rec(health, KIND_HEALTH),
         "kind=HEALTH,state=SERVING,backlog_frames=2,dropped_total=5,delivered_total=42,uptime_ms=65000")

    shutdown = struct.pack("<II", 1, 0)
    emit("shutdown_normal", rec(shutdown, KIND_SHUTDOWN), "kind=SHUTDOWN,reason=NORMAL")

    err = struct.pack("<IIQ", ERR_BAD_VERSION, 0, 7)
    emit("error_bad_version", rec(err, KIND_ERROR), "kind=ERROR,error_code=BadVersion,context_seq=7")

    payload = bytes((i * 7 + 3) & 0xFF for i in range(64))
    frame_body = bgra_micro_envelope() + payload
    emit("frame_bgra_micro", rec(frame_body, KIND_FRAME),
         "kind=FRAME,seq=1,generation=1,format=Bgra,width=4,height=4,payload_len=64,body_len=160")

    # --- ERROR: record-level ------------------------------------------------------
    emit("bad_record_version", rec(hello, KIND_HELLO, ver=2), None, "BadVersion")
    emit("bad_kind_0x0200", rec(hello, 0x0200), None, "BadKind")
    emit("body_len_zero", rec(hello, KIND_HELLO, body_len_override=0), None, "BadLength")
    emit("control_body_over_cap", rec(hello, KIND_HELLO, body_len_override=MAX_CONTROL_BODY + 1),
         None, "BadLength")
    emit("frame_payload_over_cap",
         rec(b"\x00" * 96, KIND_FRAME, body_len_override=96 + MAX_FRAME_PAYLOAD + 1), None, "BadLength")
    emit("frame_body_too_short", rec(b"\x00" * 95, KIND_FRAME), None, "BadLength")

    # --- ERROR: control body level ------------------------------------------------
    emit("hello_truncated", rec(hello[:31], KIND_HELLO), None, "Truncated")
    emit("hello_flags_nonzero", rec(struct.pack("<HHIQQII", 1, 0, 4242, 7, CLIENT_NONCE, 1, 1),
                                    KIND_HELLO), None, "ReservedNotZero")
    emit("hello_session_zero", rec(struct.pack("<HHIQQII", 1, 0, 4242, 0, CLIENT_NONCE, 1, 0),
                                   KIND_HELLO), None, "FieldInvalid")
    emit("hello_pid_zero", rec(struct.pack("<HHIQQII", 1, 0, 0, 7, CLIENT_NONCE, 1, 0),
                               KIND_HELLO), None, "FieldInvalid")
    emit("hello_bad_proto_ver", rec(struct.pack("<HHIQQII", 2, 0, 4242, 7, CLIENT_NONCE, 1, 0),
                                    KIND_HELLO), None, "BadVersion")
    emit("health_state_invalid", rec(struct.pack("<HHIQQQ", 9, 0, 0, 0, 0, 0), KIND_HEALTH),
         None, "FieldInvalid")
    emit("shutdown_reason_invalid", rec(struct.pack("<II", 9, 0), KIND_SHUTDOWN), None, "FieldInvalid")
    emit("format_announce_fps_zero", rec(struct.pack("<HHHHIQIII", 1, 1280, 720, 0, 0, 1, 100, 0, 0),
                                         KIND_FORMAT_ANNOUNCE), None, "FieldInvalid")
    emit("error_code_unknown", rec(struct.pack("<IIQ", 0x0001_9999, 0, 0), KIND_ERROR), None, "FieldInvalid")

    # --- ERROR: frame body level --------------------------------------------------
    emit("frame_payload_binding_mismatch", rec(bgra_micro_envelope() + payload[:63], KIND_FRAME),
         None, "BadLength")
    bad_magic = b"XXXX" + bgra_micro_envelope()[4:]
    emit("frame_bad_envelope_magic", rec(bad_magic + payload, KIND_FRAME), None, "PayloadInvalid")

    return out


def main() -> None:
    lines = [
        "# control-v0.1 golden vectors (M1-T4).",
        "# Generated independently by pure-Python struct.pack (LE) -",
        "# generator: tests/contract/golden/control_golden_gen.py (repo-committed, self-contained).",
        "# Layout authority: contracts/ipc/control-v0.1.md sections 1-4.",
        "# Format identical to frame_envelope_v1.txt; HEX lines concatenate to the",
        "# FULL record bytes (8B record header + body).",
        "",
    ]
    lines.extend(vectors())
    sys.stdout.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
