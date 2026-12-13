#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify live snapshot scrub against damage confined to one retained root."""

import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("cli", type=Path, help="installed tidefsctl")
parser.add_argument("scratch", type=Path, help="existing private scratch directory")
parser.add_argument("--offline", action="store_true", help="repeat verification after export, without an owner")
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
work = Path(tempfile.mkdtemp(prefix="snapshot-scrub-", dir=args.scratch.resolve(strict=True)))
print("fixture:", work, flush=True)
member = work / "member.img"
mountpoint = work / "mnt"
mountpoint.mkdir()
with member.open("xb") as image:
    image.truncate(128 << 20)
pool = "scrub" + secrets.token_hex(6)
child = f"{pool}/child"
child_mountpoint = work / "child-mnt"
child_mountpoint.mkdir()
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)
owner = None


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=16)
    print(args[:2], p.returncode, p.stdout, p.stderr, flush=True)
    assert p.returncode == expected, p
    return p.stdout


def mounted(path):
    p = sp.run(["findmnt", "-rn", "-o", "FSTYPE", "-M", path],
               capture_output=True, text=True, timeout=5)
    return p.stdout.strip() == "fuse"


def mount(phase, dataset, *opts):
    global owner
    assert owner is None and not mounted(mountpoint)
    log = work / (phase + ".log")
    initial = ["--mountpoint", mountpoint] if dataset == pool else ["--no-mount"]
    with log.open("xb") as f:
        owner = sp.Popen([cli, "pool", "import", pool, "--foreground", *initial,
                          *opts, "--devices", member],
                         env=env, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    deadline = time.monotonic() + 9
    while time.monotonic() < deadline and owner.poll() is None:
        status = sp.run([cli, "pool", "status", pool, "--json"], capture_output=True, env=env, timeout=5)
        if status.returncode == 0:
            report = json.loads(status.stdout)
            if dataset == pool and mounted(mountpoint):
                assert report["pid"] == owner.pid and report["mountpoint"] == str(mountpoint)
                return
            if dataset != pool and report["pid"] == owner.pid:
                assert report["mountpoint"] is None and not mounted(mountpoint)
                ctl("fs", "mount", dataset, mountpoint, *opts)
                assert mounted(mountpoint)
                return
        time.sleep(0.04)
    raise AssertionError(log.read_text())


def export():
    global owner
    ctl("pool", "export", pool)
    assert owner.wait(timeout=10) == 0 and not mounted(mountpoint)
    owner = None


def durable(path, payload):
    with path.open("wb") as f:
        f.write(payload)
        f.flush()
        os.fsync(f.fileno())
    with_fd = os.open(path.parent, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(with_fd)
    finally:
        os.close(with_fd)


def scrub(selector, expected=0, offline=False):
    devices = ["--devices", member] if offline else []
    result = json.loads(ctl("snapshot", "scrub", selector, "--json", *devices, expected=expected))
    assert result["snapshot"] == selector
    assert result["pass"] is (expected == 0)
    assert result["repair_attempted"] is False
    assert result["state_source"] == ("offline-explicit-devices" if offline else "live-owner")
    return result


def check_exported(expected_child, expected_root=None):
    assert owner is None and not mounted(mountpoint) and not mounted(child_mountpoint)
    before = media_hash()
    attempts = [(f"{child}@saved", expected_child), (f"{pool}@saved", expected_root)]
    for selector, expected in attempts:
        result = scrub(selector, expected=int(expected is None), offline=True)
        if expected is None:
            assert result["scan_error"] and "source_transaction_id" not in result, result
        else:
            assert result["scope"] == "retained-filesystem-snapshot", result
            comparable = dict(result, state_source="live-owner")
            del comparable["scope"]  # Only the exported scrub report names its scope.
            assert comparable == expected, result
    missing = scrub(f"{child}@missing", expected=1, offline=True)
    assert "not found" in missing["scan_error"].lower(), missing
    assert media_hash() == before
    devices = json.loads(ctl("pool", "scan", "--devices", member, "--json"))["devices"]
    assert [device["pool_state"] for device in devices] == ["EXPORTED"], devices


def check_status():
    report = json.loads(ctl("pool", "status", pool, "--json"))
    assert report["pool_name"] == pool
    assert report["owner_kind"] == "fuse" and report["pid"] == owner.pid
    assert report["mountpoint"] == str(mountpoint) and report["state"] == "Active"
    assert report["members_expected"] == report["members_present"] == 1
    assert report["members_missing"] == 0 and report["members"][0]["presence"] == "Present"
    assert report["physical_capacity"]["total_bytes"] > 0
    assert report.get("physical_capacity_error") is None
    try:
        mounted_statfs = os.statvfs(mountpoint)
    except OSError as error:
        assert error.errno == 5, error
        assert report["carrier_statfs"] is None and "Errno(5)" in report["carrier_statfs_error"]
        text = ctl("pool", "status", pool)
        assert "carrier statfs: unavailable" in text and "physical bytes: total=" in text
        pool_uuid = report["pool_uuid"]
        inventory = json.loads(ctl("pool", "status", "--json"))
        assert any(row["pool_uuid"] == pool_uuid and
                   row["status"]["carrier_statfs_error"] == report["carrier_statfs_error"]
                   for row in inventory["pools"]), inventory
    else:
        observed = report["carrier_statfs"]
        assert report["carrier_statfs_error"] is None
        assert observed["total_blocks"] == mounted_statfs.f_blocks > 0
        assert observed["free_blocks"] == mounted_statfs.f_bfree
        assert observed["avail_blocks"] == mounted_statfs.f_bavail
        assert observed["files"] == mounted_statfs.f_files
        assert observed["files_free"] == mounted_statfs.f_ffree
        assert observed["block_size"] == mounted_statfs.f_bsize
        assert observed["fragment_size"] == mounted_statfs.f_frsize
        assert observed["name_max"] == mounted_statfs.f_namemax
        text = ctl("pool", "status", pool)
        assert f"carrier statfs blocks: total={mounted_statfs.f_blocks} " in text
        assert "physical bytes: total=" in text
        inventory = json.loads(ctl("pool", "status", "--json"))
        assert any(row["pool_uuid"] == report["pool_uuid"] and
                   row["status"]["carrier_statfs"] == observed
                   for row in inventory["pools"]), inventory
    return report


def media_hash():
    with member.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


old, new, child_data = (hashlib.shake_256(tag).digest(128 * 1024 + 19)
                        for tag in (b"retained old", b"live new", b"child retained"))
file = mountpoint / "file"
try:
    ctl("pool", "create", pool, "--file-devices", "--no-mount", "--devices", member)
    mount("create", pool)
    durable(file, old)
    ctl("snapshot", "create", f"{pool}@saved")
    durable(file, new)
    ctl("filesystem", "create", child, "--no-mount", "--json")
    export()

    mount("child", child)
    durable(file, child_data)
    def refuse_unmounted_snapshot(target):
        status = sp.run([cli, "snapshot", "create", target], env=env,
                        text=True, capture_output=True, timeout=16)
        assert status.returncode == 1 and "not mounted by this live owner" in status.stderr, status

    refuse_unmounted_snapshot(f"{pool}@not-mounted")
    ctl("snapshot", "create", f"{child}@saved")
    verified_child = scrub(f"{child}@saved")
    durable(file, b"new child bytes before rollback")
    ctl("snapshot", "rollback", f"{child}@saved")
    assert file.read_bytes() == child_data
    ctl("snapshot", "create", f"{child}@temporary")
    ctl("snapshot", "destroy", f"{child}@temporary")
    scrub(f"{child}@temporary", expected=1)
    ctl("fs", "umount", child)
    assert not mounted(mountpoint)
    refuse_unmounted_snapshot(f"{child}@not-mounted")
    assert json.loads(ctl("pool", "status", pool, "--json"))["pid"] == owner.pid
    # The headless owner still has the root engine, not a second FUSE mount.
    root_from_headless = scrub(f"{pool}@saved")
    assert root_from_headless["source_transaction_id"] > 0
    export()

    mount("readonly", pool, "--read-only")
    clean_status = check_status()
    verified_root = scrub(f"{pool}@saved")
    assert verified_root == root_from_headless
    assert file.read_bytes() == new
    report = scrub(f"{pool}@missing", expected=1)
    assert "not found" in report["scan_error"].lower()
    export()

    mount("both", pool)
    ctl("fs", "mount", child, child_mountpoint)
    assert mounted(child_mountpoint) and (child_mountpoint / "file").read_bytes() == child_data
    assert scrub(f"{child}@saved") == verified_child
    assert scrub(f"{pool}@saved") == verified_root
    export()
    assert not mounted(child_mountpoint)
    if args.offline:
        check_exported(verified_child, verified_root)

    # Alter exactly one occurrence of an incompressible old-only payload
    # sequence, never a descriptor or any current-root object.
    needle = old[1103:1167]
    with member.open("r+b", buffering=0) as backing, mmap.mmap(backing.fileno(), 0) as image:
        pos = image.find(needle)
        assert pos >= 0 and image.find(needle, pos + 1) < 0, pos
        image[pos] ^= 0x80
        image.flush()
        os.fsync(backing.fileno())

    if args.offline:
        check_exported(verified_child)

    mount("damaged", pool, "--read-only")
    assert file.read_bytes() == new
    assert json.loads(ctl("pool", "scrub", pool, "--json"))["pass"] is True
    before_verify = media_hash()
    report = scrub(f"{pool}@saved", expected=1)
    assert report["scan_error"] and "source_transaction_id" not in report
    damaged_status = check_status()
    if damaged_status["carrier_statfs"] is not None:
        assert damaged_status["carrier_statfs"] == clean_status["carrier_statfs"]
    assert damaged_status["pool_uuid"] == clean_status["pool_uuid"]
    assert damaged_status["members"] == clean_status["members"]
    ctl("snapshot", "scrub", f"{pool}@saved", expected=1)
    assert media_hash() == before_verify
    assert file.read_bytes() == new
    export()

    mount("child-after", child, "--read-only")
    assert file.read_bytes() == child_data
    assert scrub(f"{child}@saved") == verified_child
    export()
    print("retained-only damage refused; live and same-name child snapshot verified", flush=True)
finally:
    if owner is not None:
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=10)
    for path in (child_mountpoint, mountpoint):
        if mounted(path):
            sp.run(["fusermount3", "-u", path], check=True, timeout=8)
        assert not mounted(path)
