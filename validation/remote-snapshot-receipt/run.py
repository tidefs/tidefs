#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify remote snapshot acknowledgement and the optional local copy."""

import argparse
import hashlib
import os
from pathlib import Path
import secrets
import socket
import subprocess as sp
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("cli", type=Path)
parser.add_argument("storage_node", type=Path)
parser.add_argument("artifacts", type=Path, help="directory that must not yet exist")
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
node = args.storage_node.resolve(strict=True)
work = args.artifacts.resolve()
work.mkdir(mode=0o700)
source_key = secrets.token_hex(32)
receiver_key = secrets.token_hex(32)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=source_key)
receiver_env = dict(env, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=receiver_key)
name = f"send-{secrets.token_hex(6)}"
member = work / "source.img"
source = work / "source"
payload = b"remote snapshot receipt witness\n" * 113


def ctl(*argv, stdout=sp.PIPE, environment=env):
    return sp.run([cli, *argv], env=environment, stdout=stdout, stderr=sp.PIPE, timeout=30)


def success(result):
    assert result.returncode == 0, (result.args, result.stdout, result.stderr)
    return result.stdout


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def stop_node(process):
    process.terminate()
    try:
        process.wait(timeout=8)
    except sp.TimeoutExpired:
        process.kill()
        process.wait()


def provision(label, node_id):
    credential = work / f"{label}.credential"
    identity = work / f"{label}.identity"
    success(ctl("cluster", "identity", "create", "--node-id", str(node_id),
                "--credential", credential, "--public-identity", identity))
    return credential, identity


def push(case, full=False, overwrite=False, *, trust=True, pin=None, client=None,
         stream_file=None):
    directory = work / case
    directory.mkdir()
    store = directory / "store"
    store.mkdir()
    received = directory / "received"
    local = directory / "copy.vfs2"
    if overwrite:
        local.write_bytes(b"existing local copy")
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{reserve.getsockname()[1]}"
    log = directory / "receiver.log"
    with log.open("wb") as diagnostics:
        launch = [node, "server", "--node-id", "2", "--bind", address,
                  "--store", store, "--fs-root", received, "--root-auth-key", receiver_key]
        if trust:
            launch.extend(["--transport-node-credential", receiver_credential,
                           "--transport-trusted-peer-identity", sender_identity])
        process = sp.Popen(launch, stdout=diagnostics, stderr=diagnostics, env=receiver_env)
        try:
            deadline = time.monotonic() + 8
            while f"listening on {address}," not in log.read_text():
                assert process.poll() is None and time.monotonic() < deadline, log.read_text()
                time.sleep(0.03)
            request = ["snapshot", "send", name, "--format", "vfssend2", "--output", local,
                       "--target-addr", address, "--node-id", "1", "--server-node-id", "2",
                       "--transport-node-credential", client or sender_credential,
                       "--transport-trusted-peer-identity", pin or receiver_identity,
                       "--devices", member]
            if stream_file is not None:
                result = sp.run([node, "client", "--node-id", "1", "--server-node-id", "2",
                                 "--connect", address,
                                 "--transport-node-credential", sender_credential,
                                 "--transport-trusted-peer-identity", pin or receiver_identity,
                                 "receive", "--file", stream_file],
                                capture_output=True, timeout=30)
            elif full:
                with open("/dev/full", "wb") as sink:
                    result = ctl(*request, stdout=sink)
            else:
                result = ctl(*request)
        finally:
            stop_node(process)
    (directory / "send.stderr").write_bytes(result.stderr)
    if result.stdout is not None:
        (directory / "send.stdout").write_bytes(result.stdout)

    if not trust or pin is not None or client is not None:
        assert result.returncode == 1 and not result.stdout, (case, result.returncode, result.stderr)
        assert b"handshake" in result.stderr, result.stderr
        assert not received.exists() and not (directory / ".received.receive-staging").exists()
        assert not local.exists()
        print(f"{case}: refused without receiver or local publication", flush=True)
        return None

    received_member = received / ".tidefs-devices" / "data0.img"
    assert received_member.is_file(), (result.returncode, result.stderr, log.read_text())
    mount = directory / "check"
    mount.mkdir()
    success(ctl("pool", "import", "tidefs", "--read-only", "--mountpoint", mount,
                "--devices", received_member, environment=receiver_env))
    try:
        assert (mount / "file").read_bytes() == payload
    finally:
        success(ctl("pool", "export", "tidefs", "--devices", received_member,
                    environment=receiver_env))

    if stream_file is not None:
        assert b"destination_root_reauthentication: yes" in success(result), result
        print(f"{case}: receiver reopened with exact payload and its own key", flush=True)
        return None

    report = result.stderr if full else result.stdout
    assert result.returncode == int(full), (case, result.returncode, report)
    assert f"pushed stream to {address}: received stream".encode() in report, report
    assert b"format=vfssend2" in report, report
    assert (b"failed to write remote receipt to stdout" in result.stderr) == full, result.stderr
    assert (b"could not also write stream" in result.stderr) == overwrite, result.stderr
    print(f"{case}: receiver reopened with exact payload; sender exited {result.returncode}", flush=True)
    return local.read_bytes()


with member.open("xb") as file:
    file.truncate(128 << 20)
success(ctl("pool", "create", name, "--mountpoint", source, "--file-devices", "--devices", member))
try:
    with (source / "file").open("wb") as file:
        file.write(payload)
        file.flush()
        os.fsync(file.fileno())
    directory = os.open(source, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)
finally:
    success(ctl("pool", "export", name, "--devices", member))

before = digest(member)
sender_credential, sender_identity = provision("sender", 1)
receiver_credential, receiver_identity = provision("receiver", 2)
other_sender_credential, _ = provision("other-sender", 1)
_, other_receiver_identity = provision("other-receiver", 2)
push("unprovisioned-receiver", trust=False)
push("different-receiver-key-same-id", pin=other_receiver_identity)
push("different-sender-key-same-id", client=other_sender_credential)
normal = push("normal", full=False)
assert normal.startswith(b"VFSSEND2") and payload in normal
stream_file = work / "normal" / "copy.vfs2"
push("file-receive-unprovisioned", trust=False, stream_file=stream_file)
push("file-receive", stream_file=stream_file)
assert push("full-stdout", full=True) == normal
assert push("full-stdout-existing-copy", full=True, overwrite=True) == b"existing local copy"
assert digest(member) == before
