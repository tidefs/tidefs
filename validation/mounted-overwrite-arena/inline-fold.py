#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Cut a confirmed inline prefix's offline fold on disposable Linux."""

import argparse
import os
from pathlib import Path
import runpy
import signal
import socket
import struct
import subprocess as sp
import tempfile
import time

fixture = runpy.run_path(str(Path(__file__).with_name("inline-submit.py")))
Case, KEY, GRAIN, FIRST = (fixture[key] for key in ("Case", "KEY", "GRAIN", "FIRST"))
DATA = (1 << 20) + (16_384 << 12)


def cold(case, count):
    previous = case.copies()
    selected = case.selected()
    case.selectors = selected
    case.cold(count, ord("Y"))
    assert case.copies() == previous


def filled(case):
    result = case.cli("inline-fold")
    assert result.returncode != 0 and not result.stdout
    for n, b in enumerate(b"XY", start=1):
        result = case.cli("inline-submit", n, 0, b)
        assert (result.returncode, result.stdout) == (0, f"inline stored: {n}\n".encode()), result.stderr
    cold(case, 2)
    return case.copies()


def generation(case):
    return tuple(struct.unpack_from("<Q", copy, 40)[0] for copy in case.selected())


def cut(case, shim, stage, expected, fail=False):
    root = case.member.parent
    arm, release, inject = (root / name for name in ("arm", "release", "inject"))
    arm.touch()
    case.marker.unlink(missing_ok=True)
    env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE=stage,
               TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_MEMBER=str(case.member),
               TIDEFS_ARENA_QA_READY=str(case.marker), TIDEFS_ARENA_QA_RELEASE=str(release),
               TIDEFS_ARENA_QA_FAIL=str(inject), TIDEFS_ARENA_QA_GENERATION="4")
    with sp.Popen(case.args("inline-fold"), stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, env=env) as proc:
        try:
            proc.stdin.write(KEY)
            proc.stdin.close()
            proc.stdin = None
            deadline = time.monotonic() + 4
            while not case.marker.exists():
                assert proc.poll() is None and time.monotonic() < deadline, stage
                time.sleep(.005)
            assert proc.poll() is None and generation(case) == expected, generation(case)
            blocked = case.cli("inline-cold")
            assert blocked.returncode != 0 and not blocked.stdout and case.claim.exists()
            if fail:
                inject.touch()
                release.touch()
                out, err = proc.communicate(timeout=3)
                assert proc.returncode != 0 and not out and b"Device" in err, (out, err)
        finally:
            if proc.poll() is None:
                proc.kill()
        if not fail:
            out, err = proc.communicate(timeout=3)
            assert (proc.returncode, out, err) == (-signal.SIGKILL, b"", b""), (out, err)
    assert generation(case) == expected


def finish(case, originals):
    result = case.cli("inline-fold")
    assert (result.returncode, result.stdout, result.stderr) == (0, b"inline folded: 2\n", b""), result.stderr
    assert generation(case) == (4, 4, 4) and case.copies() == originals
    cold(case, 0)
    case.rejected(1)


def mutate(case, offset):
    with case.member.open("r+b", buffering=0) as file:
        (value,) = os.pread(file.fileno(), 1, offset)
        assert os.pwrite(file.fileno(), bytes([value ^ 1]), offset) == 1
        os.fsync(file.fileno())


def verify_authority(case):
    mutate(case, FIRST + 4096)
    cold(case, 0)  # Old records aren't required once the fold wins.
    mutate(case, FIRST + 4096)
    mutate(case, DATA + 3 * GRAIN)
    selected, copies = case.selected(), case.copies()
    for command in ("inline-cold", "inline-fold"):
        refused = case.cli(command)
        assert refused.returncode != 0 and not refused.stdout and not case.claim.exists(), refused.stderr
    assert case.selected() == selected and case.copies() == copies
    mutate(case, DATA + 3 * GRAIN)
    cold(case, 0)
    print("PASS selected fold ignores the old bank and refuses damaged canonical bytes without fallback")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    binary = args.bin_dir.resolve() / "tidefs-compact-qa-media"
    with tempfile.TemporaryDirectory(prefix="fold-shim-") as temp:
        shim = Path(temp) / "cut.so"
        sp.run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o", shim,
                Path(__file__).with_name("cut.c"), "-ldl"], check=True, timeout=15)
        for stage, selectors, fail in (("before-witness", (3, 3, 3), False),
                ("witness", (3, 3, 4), False), ("one-normal", (4, 3, 4), False),
                ("normal-stable", (4, 4, 4), False), ("witness-sync", (3, 3, 4), True),
                ("normal-sync", (4, 4, 4), True)):
            with tempfile.TemporaryDirectory(prefix="inline-fold-", dir=args.scratch) as root:
                case = Case(binary, Path(root))
                originals = filled(case)
                cut(case, shim, stage, selectors, fail)
                cold(case, 2 if selectors[:2] == (3, 3) else 0)
                assert case.copies() == originals
                if stage == "witness":
                    cut(case, shim, "one-normal", (4, 3, 4))
                    cold(case, 0)
                    print("PASS repeat cut: old prefix after witness; canonical successor after one normal on retry")
                if stage == "normal-sync":
                    # No copy needs repair. Retry still owes a successful wait.
                    env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE="retry-sync",
                               TIDEFS_ARENA_QA_MEMBER=str(case.member))
                    refused = case.cli("inline-fold", env=env)
                    assert refused.returncode != 0 and not refused.stdout and b"Input/output error" in refused.stderr, refused
                    cold(case, 0)
                    print("PASS converged retry cannot report success without a fresh sync")
                finish(case, originals)
                if stage == "normal-stable":
                    verify_authority(case)
                print(f"PASS fold {stage}: exact live/retained view, unchanged old bank, and converged retry")


if __name__ == "__main__":
    main()
