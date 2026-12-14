# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure explicit sync and exact readback on an already mounted test tree."""

import argparse
import hashlib
import json
import os
import signal
import stat
import subprocess
import tarfile
import time
from pathlib import Path, PurePosixPath


def phase(name, operation):
    start = time.monotonic()
    result = operation()
    print(json.dumps({"phase": name, "seconds": round(time.monotonic() - start, 6),
                      "result": result}), flush=True)


def validate_tree(objects):
    for name in objects:
        path = PurePosixPath(name)
        if name == "." or path.is_absolute() or ".." in path.parts or path.as_posix() != name:
            raise ValueError(f"not a canonical relative archive path: {name!r}")
        if path.parent != PurePosixPath("."):
            parent = objects.get(path.parent.as_posix())
            if parent is None or parent[0] != "dir":
                raise ValueError(f"missing directory entry for {name!r}")


def make_manifest(archive, manifest):
    objects = {}
    with tarfile.open(archive, "r:") as reader:
        for entry in reader:
            if entry.name in objects:
                raise ValueError(f"duplicate archive entry: {entry.name!r}")
            mode = entry.mode & 0o7777
            if entry.isdir():
                value = ["dir", mode]
            elif entry.issym():
                value = ["link", entry.linkname]
            elif entry.isfile():
                with reader.extractfile(entry) as data:
                    value = ["file", mode, entry.size, hashlib.file_digest(data, "sha256").hexdigest()]
            else:
                raise ValueError(f"unsupported archive entry: {entry.name!r}")
            objects[entry.name] = value
    if not objects:
        raise ValueError("empty archive")
    validate_tree(objects)
    with manifest.open("x", encoding="utf-8") as out:
        json.dump(objects, out, sort_keys=True)
        out.write("\n")
    return len(objects)


def verify_names(root, objects):
    def fail(error):
        raise error

    actual = set()
    for directory, dirs, files in os.walk(root, followlinks=False, onerror=fail):
        for name in dirs + files:
            actual.add((Path(directory) / name).relative_to(root).as_posix())
    if actual != objects.keys():
        raise ValueError(f"namespace mismatch: extra={sorted(actual - objects.keys())[:5]}, "
                         f"missing={sorted(objects.keys() - actual)[:5]}")
    return len(actual)


def verify_stats(root, objects):
    for name, metadata in objects.items():
        path = root / name
        st = path.lstat()
        kind = metadata[0]
        if kind == "link":
            if not stat.S_ISLNK(st.st_mode) or os.readlink(path) != metadata[1]:
                raise ValueError(f"{name!r}: wrong symlink type or target")
        elif ((kind == "dir" and not stat.S_ISDIR(st.st_mode))
              or (kind == "file" and (not stat.S_ISREG(st.st_mode) or st.st_size != metadata[2]))
              or stat.S_IMODE(st.st_mode) != metadata[1]):
            raise ValueError(f"{name!r}: wrong type, mode or length")
    return len(objects)


def verify_bytes(root, objects):
    combined = hashlib.sha256()
    count = size = 0
    for name, metadata in objects.items():
        if metadata[0] != "file":
            continue
        with (root / name).open("rb") as data:
            digest = hashlib.file_digest(data, "sha256").hexdigest()
        if digest != metadata[3]:
            raise ValueError(f"{name!r}: expected SHA-256 {metadata[3]}, got {digest}")
        combined.update(os.fsencode(name) + b"\0" + bytes.fromhex(digest))
        count += 1
        size += metadata[2]
    return [count, size, combined.hexdigest()]


def sync_paths(root, names, flags):
    for name in names:
        path = root / name
        fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | flags)
        try:
            os.fsync(fd)
        except OSError as error:
            raise OSError(error.errno, error.strerror, path) from error
        finally:
            os.close(fd)
    return len(names)


def open_cut_target(pid, executable, member, mountpoint):
    owner_fd = os.pidfd_open(pid)
    proc = Path(f"/proc/{pid}")
    try:
        if (os.readlink(proc / "ns/mnt") != os.readlink("/proc/self/ns/mnt")
                or (proc / "exe").resolve(strict=True) != executable):
            raise ValueError("owner has the wrong mount namespace or executable")
        argv = (proc / "cmdline").read_bytes().split(b"\0")
        if (argv[1:3] != [b"pool", b"import"] or b"--foreground" not in argv[4:]
                or argv[4:].count(b"--mountpoint") != 1):
            raise ValueError("owner is not a foreground tidefsctl pool import")
        path_arg = argv.index(b"--mountpoint", 4) + 1
        if path_arg >= len(argv) or Path(os.fsdecode(argv[path_arg])).resolve(strict=True) != mountpoint:
            raise ValueError("owner does not name the selected mountpoint")
        expected = member.stat()
        for fd in (proc / "fd").iterdir():
            try:
                observed = fd.stat()
            except FileNotFoundError:
                continue  # The owner may close unrelated descriptors.
            if os.path.samestat(expected, observed):
                break
        else:
            raise ValueError("owner does not hold the selected member file")
        # Mountinfo uses octal escapes even when the path is quoted in argv.
        escaped = os.fsencode(mountpoint)
        for char in (b"\\", b" ", b"\t", b"\n"):
            escaped = escaped.replace(char, f"\\{char[0]:03o}".encode())
        matches = []
        for line in Path("/proc/self/mountinfo").read_bytes().split(b"\n"):
            if line:
                before, after = line.split(b" - ", 1)
                if before.split()[4] == escaped:
                    matches.append(after.split()[:2])
        if matches != [[b"fuse", b"tidefs"]]:
            raise ValueError("selected path must have exactly one TideFS FUSE mount")
        return owner_fd
    except BaseException:
        os.close(owner_fd)
        raise


def sync_tree(root, objects, owner_fd=None):
    files = [name for name, metadata in objects.items() if metadata[0] == "file"]
    dirs = sorted((name for name, metadata in objects.items() if metadata[0] == "dir"),
                  key=lambda name: (-name.count("/"), name))
    phase("fsync-files", lambda: sync_paths(root, files, 0))
    start = time.monotonic()
    count = sync_paths(root, [*dirs, "."], os.O_DIRECTORY)
    end = time.monotonic()
    result = {"phase": "fsync-directories", "seconds": round(end - start, 6), "result": count}
    if owner_fd is not None:
        signal.pidfd_send_signal(owner_fd, signal.SIGKILL)
        result["owner_cut"] = True
    print(json.dumps(result), flush=True)


UNPACK_BUDGET_SECONDS = 600


def extract_tree(archive, root, *, budget_seconds=UNPACK_BUDGET_SECONDS):
    if next(root.iterdir(), None) is not None:
        raise ValueError(f"extraction needs a fresh, empty mount: {root}")
    started = time.monotonic()
    try:
        subprocess.run(["tar", "--no-same-owner", "-xpf", str(archive), "-C", str(root)],
                       check=True, timeout=budget_seconds)
    except subprocess.TimeoutExpired:
        print(json.dumps({"phase": "extract", "status": "timeout",
                          "budget_seconds": budget_seconds,
                          "seconds": round(time.monotonic() - started, 6)}), flush=True)
        return 124
    print(json.dumps({"phase": "extract", "seconds": round(time.monotonic() - started, 6),
                      "result": 0}), flush=True)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    manifest = sub.add_parser("manifest", help="make the oracle from a trusted uncompressed tar")
    manifest.add_argument("archive", type=Path)
    manifest.add_argument("oracle", type=Path)
    extract = sub.add_parser("extract", help="unpack a trusted uncompressed tar with a ten-minute cutoff")
    extract.add_argument("archive", type=Path)
    extract.add_argument("mountpoint", type=Path)
    for action in ("sync", "sync-cut", "verify"):
        cmd = sub.add_parser(action)
        cmd.add_argument("oracle", type=Path)
        cmd.add_argument("mountpoint", type=Path)
        if action == "sync-cut":
            cmd.add_argument("--owner-pid", type=int, required=True)
            cmd.add_argument("--tidefsctl", type=Path, required=True)
            cmd.add_argument("--member-file", type=Path, required=True)
        if action == "verify":
            cmd.add_argument("--passes", choices=(1, 2), type=int, default=2)
    args = parser.parse_args()
    if args.action == "manifest":
        phase("manifest", lambda: make_manifest(args.archive, args.oracle))
        return
    if not args.mountpoint.is_mount():
        parser.error("test tree must be the root of a mount")
    if args.action == "extract":
        return extract_tree(args.archive, args.mountpoint)
    objects = json.loads(args.oracle.read_text(encoding="utf-8"))
    if not objects:
        parser.error("empty oracle")
    validate_tree(objects)
    root = args.mountpoint
    if args.action == "sync":
        sync_tree(root, objects)
    elif args.action == "sync-cut":
        executable = args.tidefsctl.resolve(strict=True)
        member = args.member_file.resolve(strict=True)
        if args.owner_pid <= 1 or not member.is_file() or member.is_relative_to(root.resolve()):
            parser.error("sync-cut requires an owner PID and an external regular member file")
        owner_fd = open_cut_target(args.owner_pid, executable, member, root.resolve(strict=True))
        try:
            sync_tree(root, objects, owner_fd)
        finally:
            os.close(owner_fd)
    else:
        for i in range(1, args.passes + 1):
            phase(f"names-{i}", lambda: verify_names(root, objects))
            phase(f"lstat-{i}", lambda: verify_stats(root, objects))
            phase(f"read-{i}", lambda: verify_bytes(root, objects))


if __name__ == "__main__":
    raise SystemExit(main())
