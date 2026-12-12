#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check one provider's worker limit with two independent mounted Pool owners."""

import argparse
import os
import secrets
from select import select
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

from run import CHUNK, MANIFEST_PATCH, PAYLOAD, PREFIX, SECOND_FILE


RUN = Path(__file__).with_name("run.py")


def until(condition, process):
    deadline = time.monotonic() + 8
    while not condition():
        assert process.poll() is None, "fixture process exited"
        assert time.monotonic() < deadline, "fixture event timed out"
        time.sleep(.025)


def expect(process, message):
    assert select([process.stdout], [], [], 5)[0], message
    assert process.stdout.readline() == message, message


def command(process):
    process.stdin.write(b"g")
    process.stdin.flush()


def scenario(cli, provider_bin, scratch, width):
    assert os.geteuid() == 0 and os.readlink("/proc/self/ns/mnt") != os.readlink("/proc/1/ns/mnt")
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)
    env.pop("TIDEFS_EXPERIMENT_HOST_MANIFEST_READ", None)
    env.pop("LD_PRELOAD", None)
    env.pop("TIDEFS_CONTENT_CHUNK_SIZE", None)

    def ctl(*args):
        result = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
        assert result.returncode == 0, (args, result.stderr)

    with tempfile.TemporaryDirectory(prefix="tidefs-manifest-width-", dir=scratch) as root:
        row = Path(root)
        sockets = row / "io"
        sockets.mkdir(mode=0o700)
        arm, held, release, peer_entered = (row / k for k in ("arm", "held", "release", "peer-entered"))
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        names = ["qawidth" + secrets.token_hex(4) for _ in range(2)]
        mounts = [row / k for k in ("a", "b")]
        members = [row / k for k in ("member-a", "member-b")]
        before = [PREFIX[:3 * CHUNK], SECOND_FILE[:3 * CHUNK]]
        owners, clients, abort_fds = [], [], []
        provider = None

        def mount(index, stage, use_provider=False):
            name, path, member = names[index], mounts[index], members[index]
            config = dict(env)
            if use_provider:
                config["TIDEFS_EXPERIMENT_HOST_MANIFEST_READ"] = str(sockets)
            with (row / f"{stage}-{index}.log").open("xb") as log:
                owner = sp.Popen([cli, "pool", "import", name, "--foreground", "--mountpoint", path,
                                  "--devices", member], env=config, stdout=log, stderr=sp.STDOUT)
            owners.append(owner)
            until(lambda: os.path.ismount(path), owner)
            until(lambda: sp.run([cli, "pool", "status", name], env=env, stdout=sp.DEVNULL,
                                stderr=sp.DEVNULL, timeout=5).returncode == 0, owner)
            if use_provider:
                device = path.stat().st_dev
                assert device != row.stat().st_dev and os.major(device) == 0
                abort_fds.append(os.open(f"/sys/fs/fuse/connections/{os.minor(device)}/abort", os.O_WRONLY))
            return owner

        def export(index, owner):
            ctl("pool", "export", names[index])
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mounts[index])

        def actor(index, kind, filename):
            process = sp.Popen([sys.executable, RUN, "actor", kind, mounts[index] / filename,
                                "0", "0", str(len(PAYLOAD)), ""], stdin=sp.PIPE, stdout=sp.PIPE, env=env)
            clients.append(process)
            expect(process, b"open\n")
            return process

        succeeded = False
        try:
            for i, member in enumerate(members):
                mounts[i].mkdir()
                with member.open("xb") as media:
                    media.truncate(256 << 20)
                ctl("pool", "create", names[i], "--file-devices", "--no-mount", "--devices", member)
                owner = mount(i, "seed")
                for name, bytes_ in (("writer", before[i]), ("guard", PAYLOAD)):
                    with (mounts[i] / name).open("xb", buffering=0) as file:
                        assert file.write(bytes_) == len(bytes_)
                        os.fsync(file.fileno())
                directory = os.open(mounts[i], os.O_DIRECTORY | os.O_RDONLY)
                try:
                    os.fsync(directory)
                finally:
                    os.close(directory)
                export(i, owner)
            with (row / "provider.log").open("xb") as log:
                provider = sp.Popen([provider_bin, sockets, str(width)], stdout=log, stderr=sp.STDOUT,
                                    env=dict(env, TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(held),
                                             TIDEFS_TEST_STALL_RELEASE=str(release), TIDEFS_TEST_STALL_MEMBER=str(members[0]),
                                             TIDEFS_TEST_PEER_MEMBER=str(members[1]), TIDEFS_TEST_PEER_ENTERED=str(peer_entered)))
            until((sockets / "manifest-read").is_socket, provider)
            owners_ab = [mount(i, "cold", True) for i in range(2)]
            assert owners_ab[0].pid != owners_ab[1].pid
            a, b = [actor(i, "manifest-writer", "writer") for i in range(2)]
            reader = actor(1, "read", "guard")
            for writer in (a, b):
                command(writer)
                expect(writer, b"staged\n")
            arm.touch(exist_ok=False)
            command(a)
            until(held.is_file, a)
            assert not peer_entered.exists()
            command(b)
            command(reader)
            expect(reader, b"verified\n")
            if width == 1:
                assert not select([b.stdout], [], [], 1.5)[0] and not peer_entered.exists()
                print("one worker: B's dispatch is live but its sync waits for A's worker", flush=True)
            else:
                until(peer_entered.is_file, provider)
                expect(b, b"verified\n")
                print("two workers: B reached the shared worker and synced before A was released", flush=True)
            assert not select([a.stdout], [], [], 0)[0]
            os.write(gate, b"g")
            expect(a, b"verified\n")
            if width == 1:
                until(peer_entered.is_file, provider)
                expect(b, b"verified\n")
            for process in clients:
                assert process.wait(timeout=15) == 0
            for i in range(2):
                export(i, owners_ab[i])
                reopened = mount(i, "reopen")
                start = CHUNK + CHUNK // 4
                assert (mounts[i] / "writer").read_bytes() == before[i][:start] + MANIFEST_PATCH + before[i][start + len(MANIFEST_PATCH):]
                assert (mounts[i] / "guard").read_bytes() == PAYLOAD
                export(i, reopened)
            print("both Pools reopened with exact writer and guard bytes", flush=True)
            succeeded = True
        finally:
            if provider is not None and provider.poll() is None:
                provider.terminate()
                provider.wait(timeout=5)
            if not succeeded:
                for owner in owners:
                    if owner.poll() is None:
                        owner.kill()
                for fd in abort_fds:
                    # An earlier clean unmount may already have retired it.
                    try:
                        os.write(fd, b"1")
                    except OSError:
                        pass
            for fd in abort_fds:
                os.close(fd)
            os.close(gate)
            for process in clients + owners:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=10)
            for path in mounts:
                if os.path.ismount(path):
                    sp.run(["umount", path], check=True, timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("provider_probe", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("width", type=int, choices=(1, 2))
    args = parser.parse_args()
    scenario(args.cli.resolve(strict=True), args.provider_probe.resolve(strict=True), args.scratch.resolve(strict=True), args.width)
