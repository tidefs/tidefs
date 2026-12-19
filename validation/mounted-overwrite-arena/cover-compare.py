#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a bounded paired WRITE+fsync workload, with final settlement."""

import argparse
import hashlib
import json
import math
import mmap
import os
import pathlib
import runpy
import secrets
import socket
import statistics
import subprocess as sp
import tempfile
import time

fixture = runpy.run_path(str(pathlib.Path(__file__).with_name("compact-write.py")))
Case, GRAIN, KEY = [fixture[k] for k in ("Case", "GRAIN", "KEY")]
ARMS = ("split", "cover", "zfs")
GRIDS = (32, 256)
STEPS = 128



def command(*args):
    p = sp.run(args, capture_output=True, timeout=30)
    if p.returncode:
        raise RuntimeError((args, p.returncode, p.stderr))
    return p.stdout.decode().strip()


def bodies():
    return [tuple(hashlib.shake_256(f"funded-compact:{i}:{name}".encode()).digest(size)
                  for name, size in (("alpha", 2 * GRAIN), ("beta", GRAIN))) for i in range(STEPS)]


def verify(target, expected):
    for name, data in zip(("alpha", "beta"), expected):
        fd = os.open(target / name, os.O_RDONLY)
        try:
            for i in range(0, len(data), GRAIN):
                assert os.pread(fd, GRAIN, i) == data[i:i + GRAIN]
            assert os.pread(fd, 1, len(data)) == b""
        finally:
            os.close(fd)


def timed(target, data, cover):
    begin = time.monotonic_ns()
    latencies = []
    root = os.open(target, os.O_RDONLY | os.O_DIRECTORY) if cover else None
    try:
        with open(target / "alpha", "r+b", buffering=0) as alpha, open(target / "beta", "r+b", buffering=0) as beta:
            with mmap.mmap(-1, 2 * GRAIN) as wide, mmap.mmap(-1, GRAIN) as narrow:
                for left, right in data:
                    wide[:], narrow[:] = left, right
                    start = time.monotonic_ns()
                    assert os.pwrite(alpha.fileno(), wide, 0) == len(wide)
                    assert os.pwrite(beta.fileno(), narrow, 0) == len(narrow)
                    if root is None:
                        os.fsync(alpha.fileno())
                        os.fsync(beta.fileno())
                    else:
                        os.fsync(root)
                    latencies.append(time.monotonic_ns() - start)
    finally:
        if root is not None:
            os.close(root)
    return begin, dict(pair_p95_ms=sorted(latencies)[math.ceil(len(latencies) * 0.95) - 1] / 1e6,
                       app_ms=(time.monotonic_ns() - begin) / 1e6)


class CompactCase(Case):
    # Both arms have the same funded admission, workers and media geometry.
    def launch(self, program, *args, key=False, env=None):
        if program.endswith("-media") and args[0] == "seed":
            args = (*args[:-1], "compare", self.grains)
        if program.endswith("-mount") and args[-1] == "--write-prepaid":
            env = dict(os.environ if env is None else env, TIDEFS_COMPACT_QA_FUNDED_BUFFER="1")
            if self.cover:
                env['TIDEFS_COMPACT_QA_COVER'] = '1'
        return super().launch(program, *args, key=key, env=env)

    def census(self):
        bin_path = self.bins / "tidefs-compact-qa-media"
        result = sp.run([bin_path, "census", self.members[0], *self.ids[0]], input=KEY,
                        capture_output=True, check=True, timeout=15)
        return list(map(int, result.stdout.split()))


def run_compact(root, bins, arm, grains, data):
    case = CompactCase.__new__(CompactCase)
    case.cover, case.grains = arm == "cover", grains
    CompactCase.__init__(case, root, bins, None, None, pair=False, overlap=True)
    try:
        for path in case.members:
            with open(path, "r+b", buffering=0) as member:
                os.posix_fallocate(member.fileno(), 0, path.stat().st_size)
                os.fsync(member.fileno())
        case.lane("read")
        case.lane("write", held_pool=0, prepaid=True)
        case.group = case.cover
        owner = case.mount(0, prepaid=True, separate=not case.cover)
        generation = case.head(0)[0]
        start_use = case.census()
        begin, row = timed(case.targets[0], data, case.cover)
        case.stop(0, owner)
        row["settled_ms"] = (time.monotonic_ns() - begin) / 1e6
        end_use = case.census()
        selectors = case.choices(0)
        assert selectors[0] == selectors[1] == selectors[2]
        published = case.head(0)[0] - generation
        assert published == (STEPS if case.cover else 2 * STEPS), published
        owner = case.mount(0, writable=False)
        verify(case.targets[0], data[-1])
        case.stop(0, owner)
        assert case.choices(0) == selectors
        row.update(publications=published, start=start_use, end=end_use, member_bytes=case.members[0].stat().st_size)
        return row
    finally:
        case.close()


def run_zfs(root, data):
    name = "tfqafund" + secrets.token_hex(4)
    target, member = root / "mnt", root / "member"
    target.mkdir()
    # Match content and record size; report the allocator headroom of
    # both arms instead of equating physical size with usable space.
    with member.open("xb", buffering=0) as file:
        os.posix_fallocate(file.fileno(), 0, 64 << 20)
        os.fsync(file.fileno())
    def use():
        return command("zfs", "get", "-Hp", "-o", "property,value", "used,available", name)
    def attach():
        command("zpool", "import", "-d", member, "-o", "cachefile=none", name)
    imported = False
    try:
        command("zpool", "create", "-o", "ashift=12", "-o", "cachefile=none", "-m", target,
                "-O", "atime=off", "-O", "checksum=blake3", "-O", "compression=off", "-O", "dedup=off",
                "-O", "recordsize=128K", "-O", "sync=standard", name, member)
        imported = True
        for file, value in (("alpha", b"A" * GRAIN + b"B" * GRAIN), ("beta", b"C" * GRAIN)):
            (target / file).write_bytes(value)
        command("zfs", "snapshot", f"{name}@retained")
        command("zpool", "sync", name)
        before = use()
        begin, row = timed(target, data, False)
        command("zpool", "sync", name)
        command("zpool", "export", name)
        imported = False
        row["settled_ms"] = (time.monotonic_ns() - begin) / 1e6
        attach()
        imported = True
        verify(target, data[-1])
        retained = root / "retained"
        retained.mkdir()
        command("zfs", "clone", "-o", f"mountpoint={retained}", "-o", "readonly=on",
                f"{name}@retained", f"{name}/verify")
        try:
            verify(retained, (b"A" * GRAIN + b"B" * GRAIN, b"C" * GRAIN))
        finally:
            command("zfs", "destroy", f"{name}/verify")
        row.update(start=before, end=use(), member_bytes=member.stat().st_size)
        return row
    finally:
        if imported:
            command("zpool", "export", name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-host", required=True)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("--compact-only", action="store_true")
    parser.add_argument("--rounds", type=int, default=3, choices=(1, 3))
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    assert command("zpool", "list", "-Ho", "name") == ""
    assert command("losetup", "-a") == ""
    data = bodies()
    for grains in GRIDS:
        samples = {}
        arms = ARMS[:2] if args.compact_only else ARMS
        for i in range(args.rounds):
            for arm in arms[i % len(arms):] + arms[:i % len(arms)]:
                with tempfile.TemporaryDirectory(prefix="compact-funded-perf-") as temp:
                    root = pathlib.Path(temp)
                    row = (run_zfs(root, data) if arm == "zfs"
                           else run_compact(root, args.bin_dir.resolve(), arm, grains, data))
                    samples.setdefault(arm, []).append(row["settled_ms"])
                    print(json.dumps(dict(arm=arm, grains=grains, round=i, **row)), flush=True)
        print(json.dumps(dict(grains=grains, medians={arm: statistics.median(v) for arm, v in samples.items()})), flush=True)
    assert command("zpool", "list", "-Ho", "name") == ""


if __name__ == "__main__":
    main()
