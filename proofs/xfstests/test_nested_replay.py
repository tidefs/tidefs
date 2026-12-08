#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the extracted namespace and attribute views against the pinned cases."""
import subprocess
import sys


def observed(row):
    out = subprocess.check_output([sys.argv[1], row], timeout=5, text=True)
    results = {}
    for line in out.splitlines():
        phase, path, *fields = line.split("\t")
        records = results.setdefault(int(phase), {})
        assert path not in records, (phase, path)
        records[path] = tuple(fields)
    return results


# The role is a symbolic inode identity, not a Linux inode number. Unlike
# file nlink below, directory nlink depends on subdirectories, not aliases.
foo = ("1", "5", "8192", "170")
hello = ("2", "2", "65536", "255")
empty = ("7", "1", "0", "0")
foo_aliases = ("mydir/foo_2", "mydir/foo_3", "mydir/x/y/foo_y_link", "mydir/x/y/z/foo_z_link")
initial = {
    "foo": foo, **dict.fromkeys(foo_aliases, foo),
    "hello": hello, "mydir/hello_2": hello, "mydir/x/y/z/qwerty": empty,
    **{path: (str(i), "-", "-", "-") for i, path in enumerate(
        ("mydir", "mydir/x", "mydir/x/y", "mydir/x/y/z"), start=3)},
}
removed = {path: (("1", "4", "8192", "170") if path in foo_aliases else image)
           for path, image in initial.items() if path != "foo"}
assert observed("065") == {0: initial, 1: removed, 2: {"hello": ("2", "1", "65536", "255")}}
assert observed("066") == {
    0: {"user.attr1": ("val1",), "user.attr3": ("val3",)},
    1: {"user.attr3": ("val3",)},
}
print("generic/065 and generic/066: exact nested aliases, payloads, and surviving xattrs match")
