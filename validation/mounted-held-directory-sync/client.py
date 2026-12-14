# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check which open directory fsync addresses after replacement rename."""
from contextlib import ExitStack
from importlib.util import module_from_spec, spec_from_file_location
import errno
import hashlib
import json
import os
from pathlib import Path
import signal
import stat
import sys

PAYLOAD = hashlib.shake_256(b"held directory fsync witness").digest(4103)
FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC


def require_errno(number, call, *args, **kwargs):
    try:
        call(*args, **kwargs)
    except OSError as error:
        assert error.errno == number, (call, error)
    else:
        raise AssertionError(f"{call.__name__} unexpectedly succeeded")


def run_write(root, witness, displaced_error, owner):
    os.umask(0)
    with ExitStack() as stack:
        pidfd = None
        if owner:
            pid, binary, member, checker = owner
            spec = spec_from_file_location("source_tree_check", checker)
            module = module_from_spec(spec)
            spec.loader.exec_module(module)
            pidfd = module.open_cut_target(int(pid), Path(binary), Path(member), root)
            stack.callback(os.close, pidfd)

        def open_dir(path):
            fd = os.open(path, FLAGS)
            stack.callback(os.close, fd)
            return fd

        source = root / "source"
        dest = root / "destination"
        removed = root / "removed"
        source.mkdir(0o750)
        dest.mkdir(0o700)
        source_fd, displaced_fd = open_dir(source), open_dir(dest)
        source_id = os.fstat(source_fd).st_ino
        displaced_id = os.fstat(displaced_fd).st_ino
        assert source_id != displaced_id
        os.rename(source, dest)
        assert dest.stat().st_ino == source_id
        held = os.fstat(displaced_fd)
        assert (held.st_ino, held.st_nlink) == (displaced_id, 0)
        removed.mkdir(0o700)
        removed_fd = open_dir(removed)
        removed_id = os.fstat(removed_fd).st_ino
        removed.rmdir()
        require_errno(errno.ENOENT, removed.stat)
        removed.mkdir(0o750)
        replacement_id = removed.stat().st_ino
        assert replacement_id != removed_id
        (removed / "replacement").write_bytes(PAYLOAD)
        with (removed / "replacement").open("rb") as replacement:
            os.fsync(replacement.fileno())
        require_errno(errno.ENOTEMPTY, removed.rmdir)
        if displaced_error:
            require_errno(errno.ENOENT, os.fsync, removed_fd)
        else:
            def describe_removed():
                st = os.fstat(removed_fd)
                return st.st_ino, st.st_nlink, st.st_mode

            failures = []
            for operation, call, expected in (
                ("fstat", describe_removed, (removed_id, 0, stat.S_IFDIR | 0o700)),
                ("listdir", lambda: os.listdir(removed_fd), []),
                ("fsync", lambda: os.fsync(removed_fd), None),
            ):
                try:
                    result = call()
                except OSError as error:
                    failures.append((operation, error.errno))
                else:
                    if result != expected:
                        failures.append((operation, result, expected))
            assert not failures, failures
            require_errno(errno.ENOENT, os.mkdir, "unreachable", 0o700, dir_fd=removed_fd)
            reopened = os.open(".", FLAGS, dir_fd=removed_fd)
            try:
                st = os.fstat(reopened)
                assert (st.st_ino, st.st_nlink, st.st_mode) == (removed_id, 0, stat.S_IFDIR | 0o700)
                assert os.listdir(reopened) == []
                os.fsync(reopened)
            finally:
                os.close(reopened)
        os.fsync(open_dir(removed))
        os.fsync(open_dir(root))

        marker = dest / "new"
        file_fd = os.open(marker, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o640)
        try:
            assert os.write(file_fd, PAYLOAD) == len(PAYLOAD)
            os.fsync(file_fd)
            file_id = os.fstat(file_fd).st_ino
        finally:
            os.close(file_fd)
        assert marker.stat().st_ino == file_id
        if displaced_error:
            require_errno(displaced_error, os.fsync, displaced_fd)
        else:
            os.fsync(displaced_fd)
        # No file sync or close for this entry before the directory sync.
        empty_fd = os.open(dest / "empty", os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        stack.callback(os.close, empty_fd)
        witness.write_text(json.dumps({
            "directory": source_id, "file": file_id, "empty": os.fstat(empty_fd).st_ino,
            "replacement": replacement_id,
        }))
        # No pathname lookup, descriptor close, or parent sync between the
        # directory acknowledgement and killing the exact mounted owner.
        os.fsync(source_fd)
        if pidfd is not None:
            signal.pidfd_send_signal(pidfd, signal.SIGKILL)
        print(f"DISPLACED_DIRECTORY_FSYNC_ERRNO={displaced_error}", flush=True)
        if pidfd is not None:
            # The process exits with the test fd still held. Running a Python
            # close callback here could surface a transport error from the
            # deliberately dead owner, after successful fsync and SIGKILL.
            os._exit(0)


def verify(root, witness):
    ids = json.loads(witness.read_text())
    for i in range(1, 3):
        assert sorted(str(p.relative_to(root)) for p in root.rglob("*")) == [
            "destination", "destination/empty", "destination/new", "removed", "removed/replacement"
        ]
        directory = (root / "destination").lstat()
        marker = root / "destination/new"
        empty = root / "destination/empty"
        file = marker.lstat()
        st_empty = empty.lstat()
        assert (directory.st_ino, directory.st_mode) == (ids["directory"], stat.S_IFDIR | 0o750)
        assert (file.st_ino, file.st_mode, file.st_size) == (
            ids["file"], stat.S_IFREG | 0o640, len(PAYLOAD)
        )
        assert (st_empty.st_ino, st_empty.st_mode, st_empty.st_size) == (
            ids["empty"], stat.S_IFREG | 0o600, 0
        )
        assert empty.read_bytes() == b""
        assert marker.read_bytes() == PAYLOAD
        replacement = (root / "removed").stat()
        assert (replacement.st_ino, replacement.st_mode) == (ids["replacement"], stat.S_IFDIR | 0o750)
        assert (root / "removed/replacement").read_bytes() == PAYLOAD
        print(f"HELD_DIRECTORY_READBACK_PASS={i}", flush=True)


def main():
    phase, mount, oracle, *args = sys.argv[1:]
    root = Path(mount).resolve(strict=True)
    witness = Path(oracle)
    if phase == "verify":
        assert not args and root.is_mount()
        verify(root, witness)
    elif phase == "ext4":
        assert not args
        run_write(root, witness, 0, [])
        verify(root, witness)
    else:
        assert phase in {"fixed", "reference"} and len(args) == 4 and root.is_mount()
        run_write(root, witness, errno.ENOENT if phase == "reference" else 0, args)


if __name__ == "__main__":
    main()
