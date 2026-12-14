#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify remote snapshot acknowledgement and the optional local copy."""

import argparse
import fcntl
import hashlib
import json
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
sync_fault = work / "fail-parent-sync.so"
sp.run(["cc", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o", sync_fault,
        Path(__file__).with_name("fail-parent-sync.c"), "-ldl"], check=True, timeout=30)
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


def config_launch(directory, address, store, received, **trust_fields):
    config = directory / "receiver.json"
    with os.fdopen(os.open(config, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as file:
        json.dump(dict(node_id=2, bind=address, store_paths=[str(store)],
                       fs_root=str(received), root_auth_key_hex=receiver_key,
                       **trust_fields), file)
    return [node, "server", "--config", config]


def reject_mixed_launch():
    directory = work / "mixed-launch"
    directory.mkdir()
    store = directory / "store"
    received = directory / "received"
    launch = config_launch(directory, "127.0.0.1:0", store, received)
    # Include the once-required endpoint flags and explicit values equal to
    # defaults. None may silently disappear into the file configuration.
    for flags in (["--node-id", "2", "--bind", "127.0.0.1:0"],
                  ["--config", str(launch[-1])], ["--store", str(store)],
                  ["--replication-factor", "1"], ["--carrier-policy", "prefer"],
                  ["--cluster-lease"], ["--rdma"]):
        result = sp.run([*launch, *flags], capture_output=True, timeout=8)
        assert result.returncode == 2 and not result.stdout, (flags, result.returncode, result.stderr)
        assert b"--config" in result.stderr and b"failed to load config file" not in result.stderr
        assert not store.exists() and not received.exists()
    print("mixed or repeated configuration sources: refused before starting the receiver", flush=True)


def reject_config(case, diagnostic, **trust_fields):
    directory = work / case
    directory.mkdir()
    store = directory / "store"
    received = directory / "received"
    launch = config_launch(directory, "127.0.0.1:0", store, received, **trust_fields)
    result = sp.run(launch, capture_output=True, timeout=8, env=receiver_env)
    assert result.returncode == 1 and not result.stdout, (case, result.returncode, result.stderr)
    assert diagnostic in result.stderr, result.stderr
    assert b"listening on" not in result.stderr and not store.exists() and not received.exists()
    print(f"{case}: refused before starting the receiver", flush=True)


def push(case, full=False, overwrite=False, *, trust=True, pin=None, client=None,
         stream_file=None, json_config=False, check_custody=False, dangling=False,
         staging_entry=None, fail_parent_sync=False):
    directory = work / case
    directory.mkdir()
    store = directory / "store"
    store.mkdir()
    received = directory / "received"
    local = directory / "copy.vfs2"
    staging = directory / ".received.receive-staging"
    unrelated = directory / "unrelated"
    if staging_entry == "symlink":
        unrelated.mkdir()
        (unrelated / "witness").write_bytes(b"not a receive directory")
        staging.symlink_to(unrelated.name, target_is_directory=True)
    elif staging_entry == "file":
        staging.write_bytes(b"not a receive directory")
    elif staging_entry == "directory":
        staging.mkdir()
        (staging / "witness").write_bytes(b"not a receive directory")
    if dangling:
        received.symlink_to("missing-target", target_is_directory=True)
    if overwrite:
        local.write_bytes(b"existing local copy")
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{reserve.getsockname()[1]}"
    log = directory / "receiver.log"
    with log.open("wb") as diagnostics:
        if json_config:
            fields = dict(transport_node_credential=str(receiver_credential),
                          transport_trusted_peer_identities=[str(sender_identity)]) if trust else {}
            launch = config_launch(directory, address, store, received, **fields)
        else:
            launch = [node, "server", "--node-id", "2", "--bind", address,
                      "--store", store, "--fs-root", received, "--root-auth-key", receiver_key]
            if trust:
                launch.extend(["--transport-node-credential", receiver_credential,
                               "--transport-trusted-peer-identity", sender_identity])
        launch_env = receiver_env
        if fail_parent_sync:
            launch_env = dict(receiver_env, LD_PRELOAD=str(sync_fault),
                              TIDEFS_TEST_RECEIVE_PARENT=str(directory))
        process = sp.Popen(launch, stdout=diagnostics, stderr=diagnostics, env=launch_env)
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
            receive = [node, "client", "--node-id", "1", "--server-node-id", "2",
                       "--connect", address,
                       "--transport-node-credential", sender_credential,
                       "--transport-trusted-peer-identity", pin or receiver_identity,
                       "receive", "--file", stream_file]
            if check_custody:
                assert stream_file is not None
                staging.mkdir()
                witness = staging / "witness"
                witness.write_bytes(b"incumbent staging")
                guard = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    for attempt in (lambda: ctl(*request),
                                    lambda: sp.run(receive, capture_output=True, timeout=30)):
                        refused = attempt()
                        assert refused.returncode == 1 and not refused.stdout, refused
                        assert b"another receive holds the destination parent" in refused.stderr, refused
                        assert not received.exists() and not local.exists()
                        assert list(staging.iterdir()) == [witness]
                        assert witness.read_bytes() == b"incumbent staging"
                    print(f"{case}: both protocols refused without touching held staging", flush=True)
                finally:
                    os.close(guard)
                witness.unlink()
                staging.rmdir()
            if stream_file is not None:
                if full:
                    with open("/dev/full", "wb") as sink:
                        result = sp.run(receive, stdout=sink, stderr=sp.PIPE, timeout=30)
                else:
                    result = sp.run(receive, capture_output=True, timeout=30)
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

    if staging_entry is not None:
        assert result.returncode == 1 and not result.stdout, result
        assert not received.exists() and not local.exists()
        if staging_entry == "directory":
            assert b"receive staging directory has no valid ownership marker" in result.stderr, result.stderr
            assert [entry.name for entry in staging.iterdir()] == ["witness"]
            assert (staging / "witness").read_bytes() == b"not a receive directory"
        elif staging_entry == "symlink":
            assert b"receive staging entry is not a directory" in result.stderr, result.stderr
            assert os.readlink(staging) == unrelated.name
            assert [entry.name for entry in unrelated.iterdir()] == ["witness"]
            assert (unrelated / "witness").read_bytes() == b"not a receive directory"
        else:
            assert b"receive staging entry is not a directory" in result.stderr, result.stderr
            assert staging.is_file() and staging.read_bytes() == b"not a receive directory"
        print(f"{case}: refused without touching the staging entry", flush=True)
        return None

    if dangling:
        assert result.returncode == 1 and not result.stdout, result
        assert b"receive target root must not already exist" in result.stderr, result.stderr
        assert received.is_symlink() and os.readlink(received) == "missing-target"
        assert not (directory / "missing-target").exists()
        assert not (directory / ".received.receive-staging").exists() and not local.exists()
        print(f"{case}: refused without changing the existing destination", flush=True)
        return None

    if not trust or pin is not None or client is not None:
        assert result.returncode == 1 and not result.stdout, (case, result.returncode, result.stderr)
        assert b"handshake" in result.stderr, result.stderr
        assert b"imported_records:" not in result.stderr, result.stderr
        assert not received.exists() and not (directory / ".received.receive-staging").exists()
        assert not local.exists()
        print(f"{case}: refused without receiver or local publication", flush=True)
        return None

    received_member = received / ".tidefs-devices" / "data0.img"
    assert received_member.is_file(), (result.returncode, result.stderr, log.read_text())
    assert not (received / ".tidefs-receive-staging-v1").exists()
    mount = directory / "check"
    mount.mkdir()
    success(ctl("pool", "import", "tidefs", "--read-only", "--mountpoint", mount,
                "--devices", received_member, environment=receiver_env))
    try:
        assert (mount / "file").read_bytes() == payload
    finally:
        success(ctl("pool", "export", "tidefs", "--devices", received_member,
                    environment=receiver_env))

    if fail_parent_sync:
        assert "test: failed final receive parent sync" in log.read_text()
        assert result.returncode == 1 and not result.stdout, result
        assert f"receive directory was published at {received}".encode() in result.stderr, result.stderr
        assert b"durability is unconfirmed; inspect the destination before retrying" in result.stderr, result.stderr
        assert not local.exists() and not staging.exists()
        print(f"{case}: exact data reopened, but the client did not receive a durable receipt", flush=True)
        return None

    if stream_file is not None:
        assert result.returncode == int(full), (case, result.returncode, result.stderr)
        if full:
            diagnostic, _, report = result.stderr.partition(b"\n")
            assert f"receive committed at {address}".encode() in diagnostic, diagnostic
            assert b"failed to write receipt to stdout" in diagnostic, diagnostic
        else:
            report = result.stdout
        assert b"destination_root_reauthentication: yes" in report, report
        print(f"{case}: receiver reopened with exact payload; client exited {result.returncode}",
              flush=True)
        return report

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
assert push("json-config", json_config=True) == normal
reject_mixed_launch()
push("json-config-wrong-sender", json_config=True, client=other_sender_credential)
push("json-config-unprovisioned", json_config=True, trust=False)
trust_error = b"transport trust requires a node credential and at least one trusted peer identity"
reject_config("json-missing-peers", trust_error, transport_node_credential=str(receiver_credential))
reject_config("json-empty-peers", trust_error, transport_node_credential=str(receiver_credential),
              transport_trusted_peer_identities=[])
reject_config("json-missing-credential", trust_error,
              transport_trusted_peer_identities=[str(sender_identity)])
reject_config("json-null-trust", b"invalid type: null", transport_node_credential=None)
reject_config("json-wrong-local-id", b"expected configured storage node 2",
              transport_node_credential=str(sender_credential),
              transport_trusted_peer_identities=[str(sender_identity)])
stream_file = work / "normal" / "copy.vfs2"
push("file-receive-unprovisioned", trust=False, stream_file=stream_file)
receive_report = push("file-receive", stream_file=stream_file)
assert push("receive-custody", stream_file=stream_file, check_custody=True) == receive_report
push("receive-staging-link", stream_file=stream_file, staging_entry="symlink")
push("receive-staging-file", staging_entry="file")
push("receive-staging-unowned-directory", stream_file=stream_file, staging_entry="directory")
push("file-receive-dangling", stream_file=stream_file, dangling=True)
push("snapshot-send-dangling", dangling=True)
push("file-receive-parent-sync-failed", stream_file=stream_file, fail_parent_sync=True)
push("snapshot-send-parent-sync-failed", fail_parent_sync=True)
assert push("file-receive-full-stdout", full=True, stream_file=stream_file) == receive_report
assert push("full-stdout", full=True) == normal
assert push("full-stdout-existing-copy", full=True, overwrite=True) == b"existing local copy"
assert digest(member) == before
