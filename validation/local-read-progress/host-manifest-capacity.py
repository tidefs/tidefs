#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check bounded hosted sync progress on one mount or across Pool owners."""

import argparse
import hashlib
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


def scenario(cli, provider_bin, scratch, width, same_mount):
    assert os.geteuid() == 0 and os.readlink("/proc/self/ns/mnt") != os.readlink("/proc/1/ns/mnt")
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)
    env.pop("TIDEFS_EXPERIMENT_HOST_MANIFEST_READ", None)
    export_row = same_mount in ("export-held", "export-release")
    early_status = same_mount == "status-loss" or export_row
    env.pop("TIDEFS_EXPERIMENT_HOST_READ_CUSTODY", None)
    if early_status:
        env["TIDEFS_EXPERIMENT_HOST_READ_CUSTODY"] = "1"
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
        status_gate = row / "status-loss"
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        layout = ("a",) if same_mount else ("a", "b")
        names = ["qawidth" + secrets.token_hex(4) for _ in layout]
        mounts = [row / k for k in layout]
        members = [row / f"member-{k}" for k in layout]
        writers = ("writer-a", "writer-b") if same_mount else ("writer", "writer")
        before = [PREFIX[:3 * CHUNK], SECOND_FILE[:3 * CHUNK]]
        cap_files = [f"queue-{i}" for i in range(32)] if same_mount == "hard-cap" else []
        owners, clients, abort_fds = [], [], []
        provider = None

        def mount(index, stage, use_provider=False, read_only=False):
            name, path, member = names[index], mounts[index], members[index]
            config = dict(env)
            if use_provider:
                config["TIDEFS_EXPERIMENT_HOST_MANIFEST_READ"] = str(sockets)
                if early_status:
                    config["TIDEFS_TEST_TRACE_MANIFEST_POST"] = "1"
                if export_row:
                    config["TIDEFS_TEST_TRACE_MANIFEST_DRAIN"] = "1"
            with (row / f"{stage}-{index}.log").open("xb") as log:
                owner = sp.Popen([cli, "pool", "import", name, "--foreground", "--mountpoint", path,
                                  *(["--read-only"] if read_only else []), "--devices", member],
                                 env=config, stdout=log, stderr=sp.STDOUT)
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

        def export_while_retiring(owner):
            record = row / "cold-0.log"
            def drain_events():
                return [line for line in record.read_text().splitlines() if line.startswith("QA_MANIFEST_DRAIN ")]

            def media_digest():
                digest = hashlib.sha256()
                with members[0].open("rb") as media:
                    while block := media.read(1 << 20):
                        digest.update(block)
                return digest.hexdigest()

            def request_export():
                return sp.run([cli, "pool", "export", names[0]], env=env, text=True,
                              capture_output=True, timeout=12)

            a = actor(0, "manifest-writer-export", writers[0])
            command(a)
            expect(a, b"staged\n")
            arm.touch(exist_ok=False)
            status_gate.touch(exist_ok=False)
            command(a)
            until(held.is_file, a)
            expect(a, b"EIO\n")
            assert not status_gate.exists() and record.read_text().count("QA_MANIFEST_POST ") == 1
            busy = request_export()
            assert busy.returncode != 0 and "export refused" in busy.stderr and "busy" in busy.stderr.lower(), busy
            assert not drain_events() and owner.poll() is None and os.path.ismount(mounts[0])
            print("open handle: export refused before destroy", flush=True)
            command(a)
            assert select([a.stdout], [], [], 5)[0], "last close did not return"
            close = a.stdout.readline().strip()
            assert close == b"closed OK", close
            assert a.wait(timeout=5) == 0 and provider.poll() is None
            before_export = media_digest()

            if same_mount == "export-release":
                with sp.Popen([cli, "pool", "export", names[0]], env=env, text=True,
                              stdout=sp.PIPE, stderr=sp.PIPE) as exporting:
                    try:
                        until(lambda: drain_events() == ["QA_MANIFEST_DRAIN start"], exporting)
                        arm.unlink()
                        os.write(gate, b"g")
                        out, err = exporting.communicate(timeout=10)
                        assert exporting.returncode == 0 and "pool exported" in out, (out, err)
                    finally:
                        if exporting.poll() is None:
                            exporting.kill()
                            exporting.wait(timeout=5)
                assert owner.wait(timeout=10) == 0 and not os.path.ismount(mounts[0])
                assert drain_events() == ["QA_MANIFEST_DRAIN start", "QA_MANIFEST_DRAIN finished true"], drain_events()
                print("released during adapter drain: export completed after release", flush=True)
            else:
                failed = request_export()
                assert failed.returncode != 0 and "FUSE filesystem teardown" in failed.stderr, failed
                assert owner.wait(timeout=10) != 0 and not os.path.ismount(mounts[0])
                assert drain_events() == ["QA_MANIFEST_DRAIN start", "QA_MANIFEST_DRAIN finished false"], drain_events()
                assert provider.poll() is None and media_digest() == before_export
                refusal = sp.run([cli, "pool", "import", names[0], "--foreground", "--no-mount", "--read-only",
                                  "--devices", members[0]], env=env, text=True, capture_output=True, timeout=10)
                assert refusal.returncode != 0 and "delegated member I/O in flight" in refusal.stderr, refusal
                assert media_digest() == before_export
                print("held past drain deadline: export failed, member unchanged, takeover refused", flush=True)
                arm.unlink()
                os.write(gate, b"g")
                # Wait until this provider has dropped all rights for the offer.
                def worker_released():
                    for fd in (Path("/proc") / str(provider.pid) / "fd").iterdir():
                        try:
                            target = os.readlink(fd)
                        except FileNotFoundError:
                            continue
                        if target == str(members[0]):
                            return False
                    return True

                until(worker_released, provider)

            reopened = mount(0, "verify-export", read_only=True)
            start = CHUNK + CHUNK // 4
            updated = before[0][:start] + MANIFEST_PATCH + before[0][start + len(MANIFEST_PATCH):]
            expect_patch = same_mount == "export-release"
            assert (mounts[0] / writers[0]).read_bytes() == (updated if expect_patch else before[0])
            assert (mounts[0] / writers[1]).read_bytes() == before[1]
            assert (mounts[0] / "guard").read_bytes() == PAYLOAD
            export(0, reopened)
            if same_mount == "export-held":
                assert media_digest() == before_export
            print(f"read-only reopen: {'exact close-staged patch' if expect_patch else 'exact predecessor'} and exact sibling/guard", flush=True)

        succeeded = False
        try:
            for i, member in enumerate(members):
                mounts[i].mkdir()
                with member.open("xb") as media:
                    media.truncate(256 << 20)
                ctl("pool", "create", names[i], "--file-devices", "--no-mount", "--devices", member)
                owner = mount(i, "seed")
                seed = [(writers[i], before[i]), ("guard", PAYLOAD)]
                if same_mount:
                    seed.append((writers[1], before[1]))
                for name, bytes_ in seed:
                    with (mounts[i] / name).open("xb", buffering=0) as file:
                        assert file.write(bytes_) == len(bytes_)
                        os.fsync(file.fileno())
                # Linux serializes concurrent fsyncs of one inode before
                # FUSE ingress. Use distinct inodes to fill the daemon FIFO.
                for name in cap_files:
                    (mounts[i] / name).touch(exist_ok=False)
                directory = os.open(mounts[i], os.O_DIRECTORY | os.O_RDONLY)
                try:
                    os.fsync(directory)
                finally:
                    os.close(directory)
                export(i, owner)
            provider_env = dict(env, TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(held),
                                TIDEFS_TEST_STALL_RELEASE=str(release), TIDEFS_TEST_STALL_MEMBER=str(members[0]))
            if early_status:
                provider_env["TIDEFS_TEST_LOSE_STATUS"] = str(status_gate)
            if not same_mount:
                provider_env.update(TIDEFS_TEST_PEER_MEMBER=str(members[1]), TIDEFS_TEST_PEER_ENTERED=str(peer_entered))
            with (row / "provider.log").open("xb") as log:
                provider = sp.Popen([provider_bin, sockets, str(width)], stdout=log, stderr=sp.STDOUT, env=provider_env)
            until((sockets / ("manifest-read-custody" if early_status else "manifest-read")).is_socket, provider)
            owners_ab = [mount(i, "cold", True) for i in range(len(layout))]
            if export_row:
                export_while_retiring(owners_ab[0])
                succeeded = True
                return
            if not same_mount:
                assert owners_ab[0].pid != owners_ab[1].pid
            second_mount = 0 if same_mount else 1
            a = actor(0, "manifest-writer-eio" if same_mount in ("failed-head", "status-loss") else "manifest-writer", writers[0])
            b = actor(second_mount, "manifest-writer-eagain" if same_mount == "control" else "manifest-writer", writers[1])
            reader = actor(second_mount, "read", "guard")
            # With A active and B queued, 31 more requests fit and one
            # reaches the hard cap. The kernel may dispatch them in any order.
            cap_clients = [actor(0, "queue-cap-sync", file) for file in cap_files]
            for writer in (a, b):
                command(writer)
                expect(writer, b"staged\n")
            arm.touch(exist_ok=False)
            if early_status:
                status_gate.touch(exist_ok=False)
            command(a)
            until(held.is_file, a)
            assert not peer_entered.exists()
            if early_status:
                expect(a, b"EIO\n")
                assert not status_gate.exists() and provider.poll() is None
            command(b)
            refused = None
            if cap_clients:
                # Wait until B and A are in the kernel queue before flooding it.
                device = mounts[0].stat().st_dev
                waiting = Path(f"/sys/fs/fuse/connections/{os.minor(device)}/waiting")
                until(lambda: int(waiting.read_text()) == 2, b)
                for process in cap_clients:
                    command(process)
                by_pipe = {process.stdout: process for process in cap_clients}
                blocked = select(list(by_pipe), [], [], 5)[0]
                assert len(blocked) == 1, f"expected one refusal, got {len(blocked)}; FUSE waiting: {waiting.read_text().strip()}"
                refused = by_pipe.pop(blocked[0])
                expect(refused, b"EBUSY\n")
                until(lambda: int(waiting.read_text()) == 33, a)
                assert not select(list(by_pipe), [], [], 0)[0]
                print("one active, 32 parked, one EBUSY at the experimental cap", flush=True)
            command(reader)
            expect(reader, b"verified\n")
            if same_mount == "control":
                expect(b, b"EAGAIN\n")
                print("control: B's fsync returned EAGAIN during the hold", flush=True)
            elif same_mount:
                assert not select([b.stdout], [], [], 1.5)[0]
                print("candidate: B waited without blocking an ordinary read on the same mount", flush=True)
            elif width == 1:
                assert not select([b.stdout], [], [], 1.5)[0] and not peer_entered.exists()
                print("one worker: B's dispatch is live but its sync waits for A's worker", flush=True)
            else:
                until(peer_entered.is_file, provider)
                expect(b, b"verified\n")
                print("two workers: B reached the shared worker and synced before A was released", flush=True)
            assert not select([a.stdout], [], [], 0)[0]
            if early_status:
                before_release = (row / "cold-0.log").read_text().count("QA_MANIFEST_POST ")
                assert before_release == 1, ("successor posted before custody came back", before_release)
            if same_mount:
                arm.unlink()
            os.write(gate, b"e" if same_mount == "failed-head" else b"g")
            if same_mount in ("failed-head", "status-loss"):
                if not early_status:
                    expect(a, b"EIO\n")
                expect(b, b"verified\n")
                if early_status:
                    assert (row / "cold-0.log").read_text().count("QA_MANIFEST_POST ") == 2
                    print("early status loss failed A once; B posted only after custody returned and synced before A retried", flush=True)
                print("B synced before A retried its failed sync", flush=True)
                command(a)
                expect(a, b"verified\n")
            else:
                expect(a, b"verified\n")
                if same_mount == "control":
                    command(b)
                if same_mount or width == 1:
                    if not same_mount:
                        until(peer_entered.is_file, provider)
                    expect(b, b"verified\n")
            if refused is not None:
                for process in cap_clients:
                    if process is not refused:
                        expect(process, b"verified\n")
                command(refused)
                expect(refused, b"verified\n")
                print("all parked callers completed and the refused caller retried", flush=True)
            for process in clients:
                assert process.wait(timeout=15) == 0
            for i in range(len(layout)):
                export(i, owners_ab[i])
                reopened = mount(i, "reopen")
                start = CHUNK + CHUNK // 4
                for writer in (0, 1) if same_mount else (i,):
                    expected = before[writer][:start] + MANIFEST_PATCH + before[writer][start + len(MANIFEST_PATCH):]
                    assert (mounts[i] / writers[writer]).read_bytes() == expected
                assert (mounts[i] / "guard").read_bytes() == PAYLOAD
                export(i, reopened)
            print("exact writer and guard bytes after cold reopen", flush=True)
            succeeded = True
        except Exception:
            for log in sorted(row.glob("*.log")):
                print(f"{log.name}: {log.read_text()[-2500:]}", flush=True)
            raise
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
                if sp.run(["findmnt", "-rn", "-M", path], stdout=sp.DEVNULL, timeout=5).returncode == 0:
                    sp.run(["umount", path], check=True, timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("provider_probe", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("width", type=int, choices=(1, 2))
    parser.add_argument("--same-mount", choices=("control", "queued", "failed-head", "hard-cap", "status-loss", "export-held", "export-release"))
    args = parser.parse_args()
    if args.same_mount and args.width != 1:
        parser.error("same-mount rows use one host worker")
    scenario(args.cli.resolve(strict=True), args.provider_probe.resolve(strict=True),
             args.scratch.resolve(strict=True), args.width, args.same_mount)
