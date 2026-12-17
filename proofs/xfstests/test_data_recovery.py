#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check full receipt images, including changes at the punch and append edges."""
import subprocess
import sys

images = {
    "56": b"\xaa" * 4096,
    "101-foo": b"\xaa" * 65536 + bytes(62464),
    "101-bar": bytes(259072),
    "57": b"\xaa" * 8192 + b"\xcc" * 4096,
    "98": b"\xaa" * 131072 + bytes(32768),
    "90": b"\xaa" * 32768 + b"\xbb" * 32768,
    "59": b"\x22" * 8000 + bytes(4096) + b"\x22" * 2904 + bytes(100) + b"\x22" * 1284,
}
for row, image in images.items():
    def outcome(data):
        return subprocess.run([sys.argv[1], row], input=data, timeout=5).returncode

    assert outcome(image) == 0
    for wrong in (b"", image[:-1], image + b"\x00", image[:-1] + b"\xff"):
        assert outcome(wrong) == 1
assert subprocess.run([sys.argv[1], "57"], input=b"\xaa" * 12288, timeout=5).returncode == 1
for edge in (7999, 8000, 12095, 12096, 14999, 15000, 15099, 15100):
    image = bytearray(images["59"])
    image[edge] ^= 0x22
    assert subprocess.run([sys.argv[1], "59"], input=image, timeout=5).returncode == 1
for wrong in (b"\xaa" * 65536, b"\xaa" * 32767 + b"\xbb" * 32769,
              b"\xaa" * 32769 + b"\xbb" * 32767):
    assert subprocess.run([sys.argv[1], "90"], input=wrong, timeout=5).returncode == 1
for wrong in (b"\xaa" * 163840, b"\xaa" * 131072 + b"\xbb" * 32768,
              b"\xaa" * 131073 + bytes(32767)):
    assert subprocess.run([sys.argv[1], "98"], input=wrong, timeout=5).returncode == 1
for row, offsets in (("101-foo", (65535, 65536, 127999)), ("101-bar", (0, 65536, 127999))):
    for offset in offsets:
        image = bytearray(images[row])
        image[offset] ^= 0xff
        assert subprocess.run([sys.argv[1], row], input=image, timeout=5).returncode == 1
print("durable data: rejected partial, extended, stale appended, and wrong punch-edge images")
