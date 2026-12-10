#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Build one disposable namespace and compare cold name lookups on Linux FUSE."""

import argparse
import json
import os
from pathlib import Path
import secrets
import statistics
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("scratch", type=Path, help="existing private scratch directory")
parser.add_argument("cli", type=Path, nargs="+", help="installed CLIs, baseline first")
parser.add_argument("--rounds", type=int, default=3)
parser.add_argument("--width", type=int, default=1024)
args = parser.parse_args()
assert 1 <= args.rounds <= 12 and 2 <= args.width <= 2048
clis = [cli.resolve(strict=True) for cli in args.cli]
work = Path(tempfile.mkdtemp(prefix="name-lookup-", dir=args.scratch.resolve(strict=True)))
print("fixture:", work, flush=True)
member = work / "member.img"
mountpoint = work / "mnt"
mountpoint.mkdir()
with member.open("xb") as image:
    image.truncate(128 << 20)
pool = "lookup" + secrets.token_hex(5)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="47" * 32)
owner = None


def ctl(cli, *argv):
    p = sp.run([cli, *argv], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, p
    return p.stdout


def mounted():
    p = sp.run(["findmnt", "-rn", "-o", "FSTYPE", "-M", mountpoint],
               capture_output=True, text=True, timeout=5)
    return p.stdout.strip() == "fuse"


def mount(cli, phase, *opts):
    global owner
    assert owner is None and not mounted()
    log = work / f"{phase}.log"
    with log.open("xb") as f:
        owner = sp.Popen([cli, "pool", "import", pool, "--foreground",
                                "--mountpoint", mountpoint, *opts, "--devices", member],
                         env=env, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline and owner.poll() is None:
        if mounted():
            status = sp.run([cli, "device", "status", pool, "--json"],
                            capture_output=True, env=env, timeout=5)
            if status.returncode == 0:
                return
        time.sleep(0.03)
    raise AssertionError(log.read_text())


def export(cli):
    global owner
    ctl(cli, "pool", "export", pool)
    assert owner.wait(timeout=10) == 0 and not mounted()
    owner = None


def sync_directory(path):
    fd = os.open(path, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def assert_missing(path):
    try:
        path.stat()
    except FileNotFoundError:
        return
    raise AssertionError(f"unexpected directory entry {path}")


wide = [mountpoint / f"wide-{i}" for i in range(8)]
narrow = [mountpoint / f"narrow-{i}" for i in range(8)]
empty_name = f"entry-{args.width - 1:04d}"
payload = b"durable name lookup sentinel\n"
try:
    ctl(clis[0], "pool", "create", pool, "--file-devices", "--no-mount", "--devices", member)
    mount(clis[0], "fixture")
    for path in wide + narrow:
        path.mkdir()
        for n in range(args.width if path in wide else 1):
            (path / f"entry-{n:04d}").touch(exist_ok=False)
    with (wide[0] / "sentinel").open("xb") as f:
        f.write(payload)
        f.flush()
        os.fsync(f.fileno())
    os.link(wide[0] / "sentinel", wide[1] / "linked")
    for path in wide + narrow + [mountpoint]:
        sync_directory(path)
    expected = {p.name: p.stat().st_ino for p in wide + narrow}
    sentinel = (wide[0] / "sentinel").stat().st_ino
    export(clis[0])

    # Fresh mount and first lookup of each name, with metadata already
    # recovered from the same fixture; no warm kernel dentry reuse.
    for run in range(args.rounds):
        for idx in (range(len(clis)) if run % 2 == 0 else reversed(range(len(clis)))):
            cli = clis[idx]
            mount(cli, f"lookup-{run}-{idx}", "--read-only")
            timings = {"wide": [], "narrow": []}
            for large, small in zip(wide, narrow):
                for path in (small, large) if run % 2 == 0 else (large, small):
                    start = time.perf_counter_ns()
                    info = path.stat()
                    elapsed = time.perf_counter_ns() - start
                    assert info.st_ino == expected[path.name]
                    timings[path.name.split("-")[0]].append(elapsed)
            print(json.dumps({"run": run, "cli": str(cli), "samples_ns": timings,
                              "median_ns": {k: statistics.median(v) for k, v in timings.items()}}),
                  flush=True)
            assert (wide[0] / "sentinel").read_bytes() == payload
            assert (wide[1] / "linked").stat().st_ino == sentinel
            assert (wide[-1] / empty_name).is_file()
            assert_missing(wide[-1] / "absent")
            export(cli)

    cli = clis[-1]
    mount(cli, "rename")
    renamed = mountpoint / "renamed"
    wide[0].rename(renamed)
    assert_missing(wide[0])
    assert renamed.stat().st_ino == expected[wide[0].name]
    assert (renamed / "sentinel").stat().st_ino == sentinel
    (renamed / "sentinel").unlink()
    assert_missing(renamed / "sentinel")
    assert (wide[1] / "linked").stat().st_ino == sentinel
    sync_directory(renamed)
    sync_directory(mountpoint)
    export(cli)
    mount(cli, "verify", "--read-only")
    assert_missing(wide[0])
    assert_missing(renamed / "sentinel")
    assert (renamed / empty_name).is_file()
    assert (wide[1] / "linked").read_bytes() == payload
    export(cli)
    print("lookup, rename, hard-link identity and export/reopen verified", flush=True)
finally:
    if owner is not None:
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=10)
    if mounted():
        sp.run(["fusermount3", "-u", mountpoint], check=True, timeout=8)
    assert not mounted()
