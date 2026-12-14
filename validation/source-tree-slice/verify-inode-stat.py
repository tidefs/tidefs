# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check mtime, ownership and link count outside the source-tree timings."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path, PurePosixPath
import stat
import tarfile


def expected_stat(archive):
    fields = {}
    children = Counter()
    with tarfile.open(archive, "r:") as reader:
        for entry in reader:
            name = entry.name
            path = PurePosixPath(name)
            if (name == "." or path.is_absolute() or ".." in path.parts
                    or path.as_posix() != name or name in fields):
                raise ValueError(f"not a distinct relative archive path: {name!r}")
            if (type(entry.mtime) is not int or (entry.uid, entry.gid) != (0, 0)
                    or entry.mode & 0o6000):
                raise ValueError(f"not a root-owned, integral-second archive entry: {name!r}")
            if entry.isdir():
                kind = "dir"
                children[path.parent.as_posix()] += 1
            elif entry.isfile():
                kind = "file"
            elif entry.issym():
                kind = "link"
            else:
                raise ValueError(f"unsupported archive entry: {name!r}")
            fields[name] = [kind, entry.mtime * 1_000_000_000]
    if not fields:
        raise ValueError("empty archive")
    for name, row in fields.items():
        parent = PurePosixPath(name).parent.as_posix()
        if parent != "." and (parent not in fields or fields[parent][0] != "dir"):
            raise ValueError(f"missing archive parent directory: {name!r}")
        row.append(2 + children[name] if row[0] == "dir" else 1)
    return fields


KINDS = {"dir": stat.S_ISDIR, "file": stat.S_ISREG, "link": stat.S_ISLNK}


def check_stat(root, fields, phase):
    checked = Counter()
    mismatch = Counter()
    examples = []
    for name, (kind, mtime_ns, nlink) in fields.items():
        st = (root / name).lstat()
        want = [True, mtime_ns, 0, 0, nlink]
        got = [KINDS[kind](st.st_mode), st.st_mtime_ns, st.st_uid, st.st_gid, st.st_nlink]
        checked[kind] += 1
        if want != got:
            mismatch[kind] += 1
            if len(examples) < 6:
                examples.append({"path": name, "kind": kind, "expected": want, "observed": got})
    if not checked:
        raise ValueError("empty stat oracle")
    return dict(stat_phase=phase, checked=checked, mismatch=mismatch, examples=examples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    manifest = sub.add_parser("manifest", help="derive stat fields from a trusted root-owned tar")
    manifest.add_argument("archive", type=Path)
    manifest.add_argument("oracle", type=Path)
    verify = sub.add_parser("verify", help="check an already mounted root-extracted archive")
    verify.add_argument("oracle", type=Path)
    verify.add_argument("mountpoint", type=Path)
    verify.add_argument("--phase", required=True, choices=("before-sync", "reopen-1", "reopen-2"))
    args = parser.parse_args()
    if args.action == "manifest":
        fields = expected_stat(args.archive)
        with args.oracle.open("x", encoding="utf-8") as out:
            json.dump(fields, out, sort_keys=True)
            out.write("\n")
        return 0
    if os.geteuid() != 0 or os.getegid() != 0 or not args.mountpoint.is_mount():
        parser.error("verify requires root:root and the root of a mount")
    fields = json.loads(args.oracle.read_text(encoding="utf-8"))
    result = check_stat(args.mountpoint, fields, args.phase)
    print(json.dumps(result), flush=True)
    return 3 if result["mismatch"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
