# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

MIB = 1 << 20
WITNESS = hashlib.shake_256(b"captured witness").digest(128 << 10)
PARENT_WITNESS = hashlib.shake_256(b"parent witness").digest(128 << 10)
POST_SNAPSHOT = hashlib.shake_256(b"post-snapshot file").digest(16 * MIB)


def write_synced(path, data):
    with path.open("xb") as file:
        assert file.write(data) == len(data), path
        os.fsync(file.fileno())


def available(path):
    stats = os.statvfs(path)
    return stats.f_bavail * stats.f_frsize


def measure(cli_path, scratch, copies, mode, named):
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)

    def cli(*args, check=True):
        completed = subprocess.run(
            [cli_path, *map(str, args)], env=env, capture_output=True, text=True, timeout=60,
        )
        if check and completed.returncode:
            raise RuntimeError(f"{args}: {completed}")
        return completed

    with tempfile.TemporaryDirectory(prefix="rollback-refill-", dir=scratch) as temporary:
        work = Path(temporary)
        name = work.name
        mount = work / "root"
        mount.mkdir()
        members = [work / f"member-{i}.img" for i in range(copies)]
        for member in members:
            with member.open("xb") as file:
                file.truncate(128 * MIB)
        roster = ("--devices", *members)
        policy = ("--redundancy", "replicated=2") if copies == 2 else ()
        created = cli("pool", "create", name, "--file-devices", "--no-mount", "--json", *policy, *roster)
        assert json.loads(created.stdout)["state"] == "EXPORTED"
        cli("filesystem", "create", name, "--no-mount", *roster)
        owner = None

        def start():
            nonlocal owner
            assert owner is None
            with (work / "owner.log").open("ab") as log:
                owner = subprocess.Popen(
                    [cli_path, "pool", "import", name, "--foreground", "--exit-on-unmount",
                     "--mountpoint", str(mount), *map(str, roster)],
                    env=env, stdout=log, stderr=log,
                )
            deadline = time.monotonic() + 15
            while owner.poll() is None and time.monotonic() < deadline:
                if os.path.ismount(mount) and cli("pool", "status", name, check=False).returncode == 0:
                    return
                time.sleep(0.1)
            raise RuntimeError((work / "owner.log").read_text())

        def stop():
            nonlocal owner
            for attempt in range(10):
                result = cli("pool", "export", name, check=False)
                if result.returncode == 0:
                    break
                if not named or "was detached but its carrier is still draining;" not in result.stderr:
                    raise RuntimeError(result)
                time.sleep(0.1 * (attempt + 1))
            else:
                raise RuntimeError(result)
            assert owner.wait(timeout=45) == 0
            owner = None
            assert not os.path.ismount(mount)

        source = f"{name}/child" if named else name
        source_mount = mount / "child" if named else mount
        snapshot = f"{source}@before"
        witness = source_mount / "witness"
        victim = source_mount / "victim"
        parent_witness = mount / "parent-witness"
        try:
            start()
            if named:
                write_synced(parent_witness, PARENT_WITNESS)
                cli("filesystem", "create", source)
                assert os.path.ismount(source_mount)
            write_synced(witness, WITNESS)
            cli("snapshot", "create", snapshot)
            write_synced(victim, POST_SNAPSHOT)
            assert victim.read_bytes() == POST_SNAPSHOT
            before = available(mount)
            if mode == "unlink":
                victim.unlink()
                root = os.open(source_mount, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(root)
                finally:
                    os.close(root)
            if mode == "rollback":
                reply = cli("snapshot", "rollback", snapshot).stdout
                assert "rolled back to snapshot 'before'" in reply, reply
            stop()
            start()
            if named:
                if not os.path.ismount(source_mount):
                    cli("filesystem", "mount", source, source_mount)
                assert os.path.ismount(source_mount)
                assert parent_witness.read_bytes() == PARENT_WITNESS
            assert witness.read_bytes() == WITNESS
            cli("snapshot", "scrub", snapshot)
            if mode == "keep":
                assert victim.read_bytes() == POST_SNAPSHOT
            else:
                assert not victim.exists()
            cold = available(mount)
            time.sleep(3)
            idle = available(mount)
            for i in range(129):
                data = hashlib.shake_256(f"refill {i}".encode()).digest(MIB)
                try:
                    write_synced(mount / f"refill-{i}", data)
                except OSError as error:
                    if error.errno != errno.ENOSPC:
                        raise
                    break
            else:
                raise AssertionError("refill failed to reach ENOSPC")
            assert witness.read_bytes() == WITNESS
            if named:
                assert parent_witness.read_bytes() == PARENT_WITNESS
            stop()
            print(json.dumps(dict(copies=copies, mode=mode, named=named, seed_bytes=len(POST_SNAPSHOT),
                                  before_bytes=before, cold_bytes=cold, idle_bytes=idle,
                                  synced_refill_bytes=i * MIB)), flush=True)
        finally:
            if owner is not None:
                cli("pool", "export", name, check=False)
                if owner.poll() is None:
                    owner.terminate()
                try:
                    owner.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    owner.kill()
                    owner.wait()
                if os.path.ismount(mount):
                    subprocess.run(["umount", str(mount)], check=True, timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Compare local filesystem rollback refill on disposable file members.")
    parser.add_argument("cli", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("--copies", type=int, choices=(1, 2), nargs="+", default=(1, 2))
    parser.add_argument("--mode", choices=("keep", "unlink", "rollback"), nargs="+", default=("keep", "unlink", "rollback"))
    parser.add_argument("--named", action="store_true", help="apply the action to a child; refill from its parent")
    args = parser.parse_args()
    if os.geteuid() != 0:
        parser.error("requires an isolated Linux guest with root, FUSE, and mount permissions")
    for copies in args.copies:
        for mode in args.mode:
            measure(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), copies, mode, args.named)
