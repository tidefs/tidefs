#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Account for member I/O through a complete offline inline window."""

import argparse
from collections import defaultdict
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess as sp
import tempfile

fixture = runpy.run_path(str(Path(__file__).with_name("inline-submit.py")))
KEY, GRAIN, FIRST, IMAGE, SELECTORS = (fixture[k] for k in ("KEY", "GRAIN", "FIRST", "IMAGE", "SELECTORS"))
FRAME = 4096
ARENA = 1 << 20
DATA = ARENA + 16_384 * FRAME
MEDIA_BYTES = DATA + 8 * GRAIN + 256 * 1024
INLINE = range(FIRST, FIRST + 4 * IMAGE, IMAGE)
SYNC = ("S", 0, 0)


def trace(file):
    rows = []
    for line in file.read_text().splitlines():
        op, offset, length = line.split()
        rows.append((op, int(offset), int(length)))
    assert rows
    return rows


def totals(rows):
    counts = defaultdict(int)
    for op, offset, length in rows:
        if op in ("S", "F"):
            counts["sync_calls"] += 1
            continue
        assert op in ("R", "W")
        if offset in INLINE:
            key = "inline"
            assert length == IMAGE
        elif offset in (0, MEDIA_BYTES - FRAME):
            key = "stamp"
            assert length == FRAME
        elif offset in SELECTORS:
            key = "selector"
            assert length == FRAME
        elif DATA <= offset < DATA + 8 * GRAIN:
            key = "body"
            assert length == GRAIN
        elif ARENA <= offset < DATA:
            key = "page"
            assert length == FRAME
        else:
            raise AssertionError((op, offset, length))
        counts[f"{op}_{key}"] += length
    return dict(counts)


def receipt(rows, position):
    offsets = tuple(INLINE)[2 * (position - 1):2 * position]
    expected = [("W", at, IMAGE) for at in offsets] + [SYNC] + [("R", at, IMAGE) for at in offsets]
    assert rows[-5:] == expected, rows[-5:]
    assert all(op == "R" for op, _, _ in rows[:-5])
    assert [at for op, at, n in rows[:-5] if n == IMAGE] == list(INLINE)


def trial(binary, library, root, repetition):
    member = root / "member"
    locks = root / "locks"
    locks.mkdir(mode=0o700)
    ids = tuple(f"{byte:02x}" * 16 for byte in (1, 2, 3))
    results = {}

    def run(label, command, *args, stdout=b"", stderr=b""):
        log = library.parent / f"{repetition}-{label}.log"
        env = dict(os.environ, LD_PRELOAD=str(library), TIDEFS_INLINE_COST_MEMBER=str(member),
                   TIDEFS_INLINE_COST_LOG=str(log))
        if label == "seed_and_arm":
            env["TIDEFS_INLINE_COST_SEED"] = "1"
        result = sp.run([binary, command, member, locks, *ids, *map(str, args)],
                        input=KEY, capture_output=True, timeout=8, env=env)
        assert (result.returncode, result.stdout, result.stderr) == (0, stdout, stderr), result.stderr
        assert not (locks / ids[0]).exists()
        rows = trace(log)
        log.unlink()
        results[label] = totals(rows)
        return rows

    seed = run("seed_and_arm", "inline-seed")
    waits = [i for i, row in enumerate(seed) if row == SYNC]
    assert len(waits) == 4
    results["base_seed"] = totals(seed[:waits[1] + 1])
    results["arm"] = totals(seed[waits[1] + 1:])
    assert results["base_seed"]["W_body"] == 3 * GRAIN
    assert results["arm"]["W_inline"] == 4 * IMAGE
    for pos, byte in enumerate(b"XY", start=1):
        receipt(run(f"submit_{pos}", "inline-submit", pos, 0, byte,
                    stdout=f"inline stored: {pos}\n".encode()), pos)
    folded = b"inline folded: 2\n"
    fold = run("fold", "inline-fold", stdout=folded)
    run("fold_retry", "inline-fold", stdout=folded)
    exact = b"".join(bytes([b]) * GRAIN for b in b"YBCABC")
    run("cold_selected", "inline-cold", stdout=exact, stderr=b"inline records: 0\n")
    first_write = next(i for i, row in enumerate(fold) if row[0] == "W")
    assert [at for op, at, n in fold[:first_write] if n == IMAGE] == list(INLINE)
    witness, normal = [i for i, row in enumerate(fold) if row == SYNC]
    assert fold[witness - 1] == ("W", SELECTORS[2], FRAME)
    assert [row for row in fold[witness + 1:normal] if row[0] == "W"] == [
        ("W", at, FRAME) for at in SELECTORS[:2]]
    assert results["fold"]["W_body"] == 3 * GRAIN and "W_inline" not in results["fold"]
    assert results["fold_retry"]["sync_calls"] == 1
    assert not any(key.startswith("W_") for key in results["fold_retry"])
    assert not any("inline" in key for key in results["cold_selected"])
    print(json.dumps({"repetition": repetition, "stages": results}, sort_keys=True), flush=True)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    binary = args.bin_dir.resolve() / "tidefs-compact-qa-media"
    with tempfile.TemporaryDirectory(prefix="cost-shim-") as temp:
        library = Path(temp) / "cost.so"
        sp.run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o", library,
                Path(__file__).with_name("inline-cost.c"), "-ldl"], check=True, timeout=15)
        expected = None
        for repetition in range(3):
            with tempfile.TemporaryDirectory(prefix="inline-cost-", dir=args.scratch) as root:
                result = trial(binary, library, Path(root), repetition)
                if expected is not None:
                    assert result == expected, "member I/O accounting varied across runs"
                expected = result


if __name__ == "__main__":
    main()
