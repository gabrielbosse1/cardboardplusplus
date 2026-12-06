#!/usr/bin/env python3
"""Verify /pose/raw hand skeleton constants and generated C++ header freshness.

Regenerates OpenHandPose.h and GripLimit.h into temporary files from
bridge/crates/cardboard-bridge/src/ovr_bones.rs, fails if either checked-in
header differs, and validates Left/Right mirror parity and distal-knuckle
auxiliary invariants across Rust tables and C++ tables.

Usage: python3 scripts/check_hand_pose_headers.py
Inputs: bridge/crates/cardboard-bridge/src/ovr_bones.rs,
        driver_cardboardplusplus/include/{OpenHandPose,GripLimit}.h,
        scripts/{gen_input_bind_pose,gen_grip_limit}.py.
Output: pass/fail diagnostics on stdout/stderr; exit 0 on match, non-zero on drift or invariant violation.
Side effects: writes only to a temporary directory cleaned up on exit.
Dependencies: Python 3 standard library.
OS: Linux, Windows, macOS.
Working directory: any; paths resolve relative to this script.
Idempotent: yes.
"""
import difflib
import math
import pathlib
import re
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
RUST_SRC = ROOT / "bridge/crates/cardboard-bridge/src/ovr_bones.rs"
OPEN_HDR = ROOT / "driver_cardboardplusplus/include/OpenHandPose.h"
GRIP_HDR = ROOT / "driver_cardboardplusplus/include/GripLimit.h"
GEN_OPEN = ROOT / "scripts/gen_input_bind_pose.py"
GEN_GRIP = ROOT / "scripts/gen_grip_limit.py"

PARENT = [
    -1, 0, 1, 2, 3, 4,
    1, 6, 7, 8, 9,
    1, 11, 12, 13, 14,
    1, 16, 17, 18, 19,
    1, 21, 22, 23, 24,
    0, 0, 0, 0, 0,
]
AUX_KNUCKLE = {26: 4, 27: 9, 28: 14, 29: 19, 30: 24}


def conj(q):
    return [q[0], -q[1], -q[2], -q[3]]


def mul(a, b):
    return [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]


def rot_vec(q, v):
    return mul(mul(q, [0.0, v[0], v[1], v[2]]), conj(q))[1:]


def qlen(q):
    return math.sqrt(sum(v * v for v in q))


def parse_rust_table(src, name):
    body = re.search(rf"const {name}:.*?=\s*\[(.*?)\n\];", src, re.S).group(1)
    rows = [[float(x) for x in m.group(1).split(",")] for m in re.finditer(r"\[([^\[\]]+)\]", body)]
    if len(rows) != 31:
        raise AssertionError(f"{name}: expected 31 rows, got {len(rows)}")
    return rows


def parse_rust_vec(src, name):
    raw = re.search(
        rf"(?:pub(?:\([^)]*\))?\s+)?const {name}:\s*\[f32;\s*\d+\]\s*=\s*\[([^\[\]]+)\];",
        src,
    ).group(1)
    return [float(x) for x in raw.split(",") if x.strip()]


def parse_cpp_table(txt, sym):
    body = re.search(rf"{sym}\[31\]\s*=\s*\{{(.*?)\}};", txt, re.S).group(1)
    rows = []
    for m in re.finditer(r"\{\s*\{([^}]+)\}\s*,\s*\{([^}]+)\}\s*\}", body):
        p = [float(x.strip().rstrip("f")) for x in m.group(1).split(",")]
        q = [float(x.strip().rstrip("f")) for x in m.group(2).split(",")]
        rows.append((p, q))
    if len(rows) != 31:
        raise AssertionError(f"{sym}: expected 31 rows, got {len(rows)}")
    return rows


def compose_fk(table_rows):
    fk_pos = [[0.0, 0.0, 0.0] for _ in range(31)]
    fk_rot = [[1.0, 0.0, 0.0, 0.0] for _ in range(31)]
    for i in range(1, 31):
        p = PARENT[i]
        off = rot_vec(fk_rot[p], table_rows[i][0])
        fk_pos[i] = [fk_pos[p][k] + off[k] for k in range(3)]
        fk_rot[i] = mul(fk_rot[p], table_rows[i][1])
    return fk_pos, fk_rot


def check_header_freshness():
    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = pathlib.Path(tmp)
        gen_open = tmp_dir / "OpenHandPose.h"
        gen_grip = tmp_dir / "GripLimit.h"
        subprocess.run(
            [sys.executable, str(GEN_OPEN), str(RUST_SRC), str(gen_open)],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        subprocess.run(
            [sys.executable, str(GEN_GRIP), str(RUST_SRC), str(gen_grip)],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        for checked_in, regenerated in ((OPEN_HDR, gen_open), (GRIP_HDR, gen_grip)):
            expected = regenerated.read_text(encoding="utf-8")
            actual = checked_in.read_text(encoding="utf-8")
            if actual != expected:
                diff = "".join(
                    difflib.unified_diff(
                        actual.splitlines(keepends=True),
                        expected.splitlines(keepends=True),
                        fromfile=str(checked_in.relative_to(ROOT)),
                        tofile=f"regenerated/{checked_in.name}",
                    )
                )
                sys.stderr.write(f"ERROR: {checked_in.relative_to(ROOT)} is out of sync with {RUST_SRC.relative_to(ROOT)}:\n{diff}\n")
                sys.exit(1)


def check_parity_invariants():
    src = RUST_SRC.read_text(encoding="utf-8")
    pos_l = parse_rust_table(src, "BIND_POS_LEFT")
    pos_r = parse_rust_table(src, "BIND_POS_RIGHT")
    quat_l = parse_rust_table(src, "BIND_QUAT_LEFT")
    quat_r = parse_rust_table(src, "BIND_QUAT_RIGHT")
    raw_pos_l = parse_rust_vec(src, "RAW_WRIST_POS_LEFT")
    raw_pos_r = parse_rust_vec(src, "RAW_WRIST_POS_RIGHT")
    raw_quat_l = parse_rust_vec(src, "RAW_WRIST_QUAT_LEFT")
    raw_quat_r = parse_rust_vec(src, "RAW_WRIST_QUAT_RIGHT")

    assert abs(raw_pos_l[0] + raw_pos_r[0]) < 1e-7
    assert abs(raw_pos_l[1] - raw_pos_r[1]) < 1e-7
    assert abs(raw_pos_l[2] - raw_pos_r[2]) < 1e-7
    assert abs(qlen(raw_quat_l) - 1.0) < 1e-6
    assert abs(qlen(raw_quat_r) - 1.0) < 1e-6
    assert abs(raw_quat_l[0] - raw_quat_r[0]) < 1e-7
    assert abs(raw_quat_l[1] - raw_quat_r[1]) < 1e-7
    assert abs(raw_quat_l[2] + raw_quat_r[2]) < 1e-7
    assert abs(raw_quat_l[3] + raw_quat_r[3]) < 1e-7

    for i in range(31):
        assert abs(pos_l[i][0] + pos_r[i][0]) <= 2e-6, f"BIND_POS x mirror bone {i}"
        assert abs(pos_l[i][1] - pos_r[i][1]) <= 2e-6, f"BIND_POS y match bone {i}"
        assert abs(pos_l[i][2] - pos_r[i][2]) <= 2e-6, f"BIND_POS z match bone {i}"
        assert abs(qlen(quat_l[i]) - 1.0) < 2e-6, f"BIND_QUAT_LEFT unit norm bone {i}"
        assert abs(qlen(quat_r[i]) - 1.0) < 2e-6, f"BIND_QUAT_RIGHT unit norm bone {i}"
        q_mirror = [quat_l[i][0], quat_l[i][1], -quat_l[i][2], -quat_l[i][3]]
        want_r = q_mirror if i <= 1 else mul(q_mirror, [0.0, 1.0, 0.0, 0.0])
        dot = abs(sum(a * b for a, b in zip(want_r, quat_r[i])))
        assert dot > 0.999999, f"BIND_QUAT L/R parity bone {i}: dot={dot}"

    for aux, k in AUX_KNUCKLE.items():
        for j in range(3):
            assert abs(pos_l[aux][j] - pos_l[k][j]) < 1e-6
            assert abs(pos_r[aux][j] - pos_r[k][j]) < 1e-6
        assert abs(sum(a * b for a, b in zip(quat_l[aux], quat_l[k]))) > 0.999999
        assert abs(sum(a * b for a, b in zip(quat_r[aux], quat_r[k]))) > 0.999999

    open_txt = OPEN_HDR.read_text(encoding="utf-8")
    grip_txt = GRIP_HDR.read_text(encoding="utf-8")
    for label, left_rows, right_rows in (
        ("OpenHandPose.h", parse_cpp_table(open_txt, "kOpenHandLeft"), parse_cpp_table(open_txt, "kOpenHandRight")),
        ("GripLimit.h", parse_cpp_table(grip_txt, "kGripLimitLeft"), parse_cpp_table(grip_txt, "kGripLimitRight")),
    ):
        assert left_rows[0] == ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0])
        assert right_rows[0] == ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0])
        for j in range(3):
            assert abs(left_rows[1][0][j] - raw_pos_l[j]) < 1e-6, f"{label} left wrist pos"
            assert abs(right_rows[1][0][j] - raw_pos_r[j]) < 1e-6, f"{label} right wrist pos"
        assert abs(sum(a * b for a, b in zip(left_rows[1][1], raw_quat_l))) > 0.999999
        assert abs(sum(a * b for a, b in zip(right_rows[1][1], raw_quat_r))) > 0.999999

        fk_pos_l, fk_rot_l = compose_fk(left_rows)
        fk_pos_r, fk_rot_r = compose_fk(right_rows)
        for i in range(31):
            assert abs(fk_pos_l[i][0] + fk_pos_r[i][0]) < 5e-6, f"{label} FK x mirror bone {i}"
            assert abs(fk_pos_l[i][1] - fk_pos_r[i][1]) < 5e-6, f"{label} FK y match bone {i}"
            assert abs(fk_pos_l[i][2] - fk_pos_r[i][2]) < 5e-6, f"{label} FK z match bone {i}"
            q_m = [fk_rot_l[i][0], fk_rot_l[i][1], -fk_rot_l[i][2], -fk_rot_l[i][3]]
            want = q_m if i <= 1 else mul(q_m, [0.0, 1.0, 0.0, 0.0])
            dot = abs(sum(a * b for a, b in zip(want, fk_rot_r[i])))
            assert dot > 0.99999, f"{label} FK rot mirror bone {i}: dot={dot}"
        for aux, k in AUX_KNUCKLE.items():
            for j in range(3):
                assert abs(left_rows[aux][0][j] - fk_pos_l[k][j]) < 2e-6
                assert abs(right_rows[aux][0][j] - fk_pos_r[k][j]) < 2e-6
            assert abs(sum(a * b for a, b in zip(left_rows[aux][1], fk_rot_l[k]))) > 0.999999
            assert abs(sum(a * b for a, b in zip(right_rows[aux][1], fk_rot_r[k]))) > 0.999999


def main():
    check_header_freshness()
    check_parity_invariants()
    print("OK: OpenHandPose.h and GripLimit.h match generators and /pose/raw parity invariants.")


if __name__ == "__main__":
    main()
