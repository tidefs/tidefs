#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise offline pair storage, terminal receipt and cold replay on Linux."""

import argparse
import os
from pathlib import Path
import signal
import socket
import subprocess as sp
import tempfile
import time

KEY = bytes(range(32))
GRAIN = 1 << 17
FIRST = (1 << 20) + 34 * 4096
IMAGE = GRAIN + 4096
SELECTORS = (282624, 286720, 290816)


class Case:
    def __init__(self, binary, root):
        self.binary = binary
        self.member = root / "member"
        self.marker = root / "reached"
        self.locks = root / "locks"
        self.locks.mkdir(mode=0o700)
        self.ids = tuple(f"{byte:02x}" * 16 for byte in (1, 2, 3))
        self.claim = self.locks / self.ids[0]
        result = self.cli("inline-seed")
        assert (result.returncode, result.stdout, result.stderr) == (0, b"", b""), result
        self.selectors = self.selected()

    def args(self, command, *args):
        return [self.binary, command, self.member, self.locks, *self.ids, *map(str, args)]

    def cli(self, command, *args, env=None):
        return sp.run(self.args(command, *args), input=KEY, capture_output=True, timeout=5, env=env)

    def read(self, *offsets, size):
        with self.member.open("rb", buffering=0) as file:
            return [os.pread(file.fileno(), size, offset) for offset in offsets]

    def selected(self):
        return self.read(*SELECTORS, size=4096)

    def copies(self):
        return self.read(*(FIRST + i * IMAGE for i in range(4)), size=IMAGE)

    def cold(self, count, first):
        result = self.cli("inline-cold")
        assert (result.returncode, result.stderr) == (0, f"inline records: {count}\n".encode()), result.stderr
        assert result.stdout == b"".join(bytes([b]) * GRAIN for b in bytes([first]) + b"BCABC")
        assert self.selected() == self.selectors and not self.claim.exists()

    def rejected(self, position):
        previous = self.copies()
        result = self.cli("inline-submit", position, 0, ord("Z"))
        assert result.returncode != 0 and not result.stdout, result.stderr
        assert self.selected() == self.selectors and self.copies() == previous and not self.claim.exists()


def clean(case):
    case.rejected(2)  # Cannot jump an empty predecessor.
    for position, byte in enumerate(b"XY", start=1):
        result = case.cli("inline-submit", position, 0, byte)
        assert (result.returncode, result.stdout, result.stderr) == (0, f"inline stored: {position}\n".encode(), b""), result.stderr
        case.rejected(position)  # A conflicting retry cannot reuse the same binding.
        case.cold(position, byte)
    case.rejected(3)
    print("PASS offline pair: exact ordered receipts, no gap, no retry overwrite, bounded capacity")


def interrupted(case, shim, stage, changed, count):
    previous = case.copies()
    env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_INLINE_CUT=stage,
               TIDEFS_INLINE_MEMBER=str(case.member), TIDEFS_INLINE_MARKER=str(case.marker))
    cut = stage in ("before-first", "after-first", "after-second", "after-sync", "readback-cut")
    if cut:
        with sp.Popen(case.args("inline-submit", 1, 0, ord("X")), stdin=sp.PIPE,
                      stdout=sp.PIPE, stderr=sp.PIPE, env=env) as proc:
            try:
                proc.stdin.write(KEY)
                proc.stdin.close()
                proc.stdin = None
                deadline = time.monotonic() + 4
                while not case.marker.exists():
                    assert proc.poll() is None and time.monotonic() < deadline, stage
                    time.sleep(.005)
                assert proc.poll() is None and case.claim.exists()
                result = case.cli("inline-cold")
                assert result.returncode != 0 and not result.stdout and case.claim.exists(), result.stderr
                result = case.cli("inline-submit", 1, 0, ord("Z"))
                assert result.returncode != 0 and not result.stdout and case.claim.exists(), result.stderr
            finally:
                if proc.poll() is None:
                    proc.kill()
            out, err = proc.communicate(timeout=3)
            assert (proc.returncode, out, err) == (-signal.SIGKILL, b"", b""), (proc.returncode, out, err)
    else:
        result = case.cli("inline-submit", 1, 0, ord("X"), env=env)
        message = b"receipt readback mismatch" if stage == "readback-mismatch" else b"Input/output error"
        assert result.returncode != 0 and not result.stdout and message in result.stderr, result.stderr
    seen = case.copies()
    assert tuple(before != after for before, after in zip(previous, seen)) == changed
    if stage == "second-short":
        assert seen[1][:IMAGE // 2] == seen[0][:IMAGE // 2]
        assert seen[1][IMAGE // 2:] == previous[1][IMAGE // 2:]
    if count is None:
        assert seen[0][:IMAGE // 2] != previous[0][:IMAGE // 2]
        assert seen[0][IMAGE // 2:] == previous[0][IMAGE // 2:]
        result = case.cli("inline-cold")
        assert result.returncode != 0 and not result.stdout and not case.claim.exists(), result.stderr
        case.rejected(1)
        case.rejected(2)
        verdict = "cold reopen refuses the torn first copy beside an empty mate"
    else:
        case.cold(count, ord("X" if count else "A"))
        if count:
            case.rejected(1)
        if count and (not changed[1] or stage == "second-short"):
            case.rejected(2)  # An exact mate can serve cold, but cannot authorize append.
        verdict = f"exact {'successor' if count else 'predecessor'} on cold reopen"
    assert case.selected() == case.selectors and case.copies() == seen  # No cold repairs.
    print(f"PASS {stage}: no receipt; {verdict}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    binary = args.bin_dir.resolve() / "tidefs-compact-qa-media"
    with tempfile.TemporaryDirectory(prefix="inline-shim-") as temp:
        shim = Path(temp) / "inline.so"
        sp.run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o", shim,
                Path(__file__).with_name("inline-cut.c"), "-ldl"], check=True, timeout=15)
        with tempfile.TemporaryDirectory(prefix="inline-submit-", dir=args.scratch) as root:
            clean(Case(binary, Path(root)))
        for stage, changed, count in (
                ("before-first", (False, False, False, False), 0),
                ("first-error", (False, False, False, False), 0),
                ("first-short", (True, False, False, False), None),
                ("after-first", (True, False, False, False), 1),
                ("second-error", (True, False, False, False), 1),
                ("second-short", (True, True, False, False), 1),
                ("after-second", (True, True, False, False), 1),
                ("sync-error", (True, True, False, False), 1),
                ("after-sync", (True, True, False, False), 1),
                ("readback-cut", (True, True, False, False), 1),
                ("readback-mismatch", (True, True, False, False), 1)):
            with tempfile.TemporaryDirectory(prefix="inline-submit-", dir=args.scratch) as root:
                interrupted(Case(binary, Path(root)), shim, stage, changed, count)


if __name__ == "__main__":
    main()
