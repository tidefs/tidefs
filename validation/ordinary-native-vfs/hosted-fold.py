# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Probe a settled retaining fold and the first-selector crash cut.

Run only in an isolated Linux guest. Capture two adjacent settled images
from the same hosted fixture, immediately before and after the retaining
fold. Use a named file and independently captured cold userspace bytes.
This only constructs crash-cut copies; neither input image is written.
"""

import argparse
import importlib.util
from pathlib import Path
import shutil


shared = importlib.util.spec_from_file_location('hosted_delta', Path(__file__).with_name('hosted-delta.py'))
delta = importlib.util.module_from_spec(shared)
shared.loader.exec_module(delta)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('before', type=Path)
    p.add_argument('folded', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('target', help='pool/dataset')
    p.add_argument('relative')
    p.add_argument('expected', type=Path)
    args = p.parse_args()
    if args.before.stat().st_size != args.folded.stat().st_size:
        p.error('expected the same member geometry')
    old, new = delta.settled(args.before), delta.settled(args.folded)
    n = delta.number(new, 8)
    tip = delta.number(new, 16)
    if n != delta.number(old, 8) + 1 or tip % delta.ALIGN or tip < 294912:
        p.error('expected adjacent settled span choices')
    desc = delta.read_at(args.folded, tip, 144)
    length = delta.number(desc, 72)
    if (desc[:8] != b'TFRAWDES' or delta.number(desc, 8) != n
            or desc[32:72] != old[16:56] or desc[112:] != new[24:56]
            or not 17 <= length <= 32 << 20):
        p.error('expected an adjacent full inventory fold, not a detached delta')
    start = delta.number(desc, 16)
    original_stop = delta.read_at(args.before, start, delta.RECORD_HEADER_LEN)
    if original_stop == bytes(delta.RECORD_HEADER_LEN) or delta.number(original_stop, 88) == n:
        p.error('fixture must leave foreign-epoch bytes at the successor before the fold')
    if delta.read_at(args.folded, start, delta.RECORD_HEADER_LEN) != bytes(delta.RECORD_HEADER_LEN):
        p.error('expected the completed fold to have initialized its zero stop')
    expected = args.expected.read_bytes()
    mountpoint = args.scratch / 'mounted'
    args.scratch.mkdir(mode=0o700)
    mountpoint.mkdir()
    pool = args.target.split('/', 1)[0]

    def mount(image, mode, refuse=False):
        before = delta.digest(image)
        delta.mount_native(str(args.cli.resolve()), pool, args.target, image, mountpoint,
                           mode, expected, args.relative, refuse=refuse)
        assert delta.digest(image) == before, f'native admission changed {image.name}'

    def clone(name):
        image = args.scratch / name
        shutil.copyfile(args.folded, image)
        return image

    mount(clone('settled.img'), '--read-only')
    mate_written = clone('both-selectors-stale-stop.img')
    delta.write_at(mate_written, start, original_stop)
    mount(mate_written, '--read-only')

    split = clone('first-selector-stale-stop.img')
    delta.write_at(split, delta.SELECTORS[1 - n % 2], old)
    delta.write_at(split, start, original_stop)
    mount(split, '--read-only')
    mount(split, '--range-writes', refuse=True)

    wrong_slot = clone('wrong-first-selector.img')
    delta.write_at(wrong_slot, delta.SELECTORS[n % 2], old)
    delta.write_at(wrong_slot, start, original_stop)
    mount(wrong_slot, '--read-only', refuse=True)

    missing_mate = clone('missing-predecessor.img')
    delta.write_at(missing_mate, delta.SELECTORS[1 - n % 2], bytes(delta.SELECTOR_LEN))
    delta.write_at(missing_mate, start, original_stop)
    mount(missing_mate, '--read-only', refuse=True)

    current_epoch = clone('damaged-current-epoch.img')
    delta.write_at(current_epoch, delta.SELECTORS[1 - n % 2], old)
    delta.write_at(current_epoch, start, original_stop[:88] + n.to_bytes(8, 'little'))
    mount(current_epoch, '--read-only', refuse=True)
    print('native hosted fold: exact RO first-selector cut; wrong slot, missing mate, current epoch and writer refused')


if __name__ == '__main__':
    main()
