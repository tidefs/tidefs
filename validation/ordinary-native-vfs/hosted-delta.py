# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read and repair a real hosted delta through the ordinary native VFS carrier.

Use only inside a disposable Linux guest with the matching VFS module loaded.
Both inputs are closed images from one fixture, with adjacent span choices.
The expected file was captured independently from the userspace fixture.
"""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess


ALIGN = 4096
SELECTORS = (274432, 278528)
SELECTOR_LEN = 88
RECORD_HEADER_LEN = 96


def number(buf, at):
    return int.from_bytes(buf[at:at + 8], "little")


def read_at(image, at, n):
    with image.open("rb") as file:
        file.seek(at)
        contents = file.read(n)
    if len(contents) != n:
        raise ValueError(f"short read on {image} at {at}")
    return contents


def write_at(image, at, data):
    with image.open("r+b", buffering=0) as file:
        file.seek(at)
        if file.write(data) != len(data):
            raise OSError("short fixture write")
        os.fsync(file.fileno())


def settled(image):
    copies = [read_at(image, at, SELECTOR_LEN) for at in SELECTORS]
    if copies[0] != copies[1] or not copies[0].startswith(b"TFRAWSEL"):
        raise ValueError(f"expected settled span selectors in {image}")
    return copies[0]


def delta_contains(image, tip, encoded_len, witness):
    # Locate the witness only. The installed readers authenticate the wire.
    payload = read_at(image, tip + ALIGN, encoded_len)
    width = payload[16]
    row_size = 49 + 2 * width
    if not 1 <= width <= 8 or number(payload, 8) or (len(payload) - 17) % row_size:
        raise ValueError("unexpected detached inventory rows")
    for start in range(17, len(payload), row_size):
        address = int.from_bytes(payload[start + 32:start + 32 + width], "little")
        length = int.from_bytes(payload[start + 32 + width:start + 32 + 2 * width], "little")
        if length > 512 * 1024 or address + RECORD_HEADER_LEN + length > tip:
            raise ValueError("detached object outside fixture geometry")
        if witness in read_at(image, address + RECORD_HEADER_LEN, length):
            return True
    return False


def digest(image):
    with image.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def run(*args, required=True):
    result = subprocess.run(args, check=required, text=True, capture_output=not required)
    if not required and result.returncode:
        print(result.stderr, end="")
    return result.returncode


def mount_native(cli, pool, target, image, mountpoint, access, expected, relative, refuse=False):
    before = len(Path("/proc/self/mountinfo").read_text().splitlines())
    import_status = run(cli, "pool", "import", pool, "--owner", "kernel", access,
                        "--no-mount", "--devices", image, required=not refuse)
    if import_status:
        assert refuse
        return
    mounted = False
    try:
        status = run(cli, "filesystem", "mount", target, mountpoint,
                     "--owner", "kernel", access, required=not refuse)
        mounted = status == 0
        if refuse:
            if mounted:
                raise AssertionError("corrupt selected delta mounted")
            return
        mounts = Path("/proc/self/mountinfo").read_text().splitlines()
        assert len(mounts) > before
        assert any(row.split()[4] == str(mountpoint) and row.split(" - ")[1].split()[0] == "tidefs"
                   for row in mounts), "not the ordinary native filesystem"
        assert (mountpoint / relative).read_bytes() == expected
    finally:
        if mounted:
            run("umount", mountpoint)
        run(cli, "pool", "export", pool, "--owner", "kernel")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("predecessor", type=Path)
    parser.add_argument("selected", type=Path)
    parser.add_argument("scratch", type=Path, help="directory that must not yet exist")
    parser.add_argument("target", help="POOL/FILESYSTEM from the images")
    parser.add_argument("relative", type=Path, help="fixture file path within the mounted dataset")
    parser.add_argument("expected", type=Path, help="userspace readback of that file")
    parser.add_argument("witness", type=Path, help="unique contiguous marker in the hosted payload and expected file")
    args = parser.parse_args()
    pool, _, dataset = args.target.partition("/")
    if not pool or not dataset or args.relative.is_absolute() or ".." in args.relative.parts:
        parser.error("pass a named dataset and a safe relative fixture path")
    if any(not stat.S_ISREG(image.stat().st_mode) for image in (args.predecessor, args.selected)):
        parser.error("inputs must be regular-file images; original media is never opened writable")
    cli = args.cli.resolve(strict=True)
    old = settled(args.predecessor)
    new = settled(args.selected)
    generation = number(new, 8)
    tip = number(new, 16)
    size = args.selected.stat().st_size
    if generation != number(old, 8) + 1 or tip % ALIGN or not 0 < tip < size - 2 * ALIGN:
        parser.error("expected one adjacent hosted delta; do not capture after a base fold")
    desc = read_at(args.selected, tip, 80)
    if (desc[:8] != b"TFRAWDES" or number(desc, 8) != generation
            or desc[32:72] != old[16:56] or not number(desc, 72) >> 63):
        parser.error("selected tip is not a direct detached delta of the predecessor")
    expected = args.expected.read_bytes()
    witness = args.witness.read_bytes()
    encoded_len = number(desc, 72) & ((1 << 63) - 1)
    if (len(witness) < 32 or expected.count(witness) != 1 or not 17 < encoded_len <= ALIGN
            or not delta_contains(args.selected, tip, encoded_len, witness)):
        parser.error("the expected file must contain a unique marker stored in the selected delta")
    scratch = args.scratch.resolve()
    if any(ch.isspace() for ch in str(scratch)):
        parser.error("scratch path must not need mountinfo escaping")
    scratch.mkdir(mode=0o700)
    mountpoint = scratch / "mounted"
    mountpoint.mkdir()
    selected_digest = digest(args.selected)

    def clone(name):
        target = scratch / name
        shutil.copyfile(args.selected, target)
        return target

    clean = clone("settled.img")
    mount_native(cli, pool, args.target, clean, mountpoint, "--read-only", expected, args.relative)
    assert digest(clean) == selected_digest, "native RO changed settled media"

    split = clone("split.img")
    mate = SELECTORS[1 - generation % 2]
    write_at(split, mate, old)
    split_digest = digest(split)
    mount_native(cli, pool, args.target, split, mountpoint, "--read-only", expected, args.relative)
    assert digest(split) == split_digest, "native RO repaired a split"
    mount_native(cli, pool, args.target, split, mountpoint, "--range-writes", expected, args.relative)
    assert settled(split) == new and digest(split) == selected_digest, "repair did not change exactly the mate"

    damaged = clone("corrupt.img")
    offset = tip + ALIGN
    value = read_at(damaged, offset, 1)[0]
    write_at(damaged, offset, bytes([value ^ 1]))
    corrupt_digest = digest(damaged)
    mount_native(cli, pool, args.target, damaged, mountpoint, "--read-only", expected, args.relative, refuse=True)
    assert digest(damaged) == corrupt_digest
    print("native hosted delta: settled read, split read and repair, and corruption refusal")


if __name__ == "__main__":
    main()
