# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import hashlib
import mmap
import os
from pathlib import Path
import runpy
import secrets
import shutil
import subprocess as sp
import sys
import tempfile

RAW_CHOICE_BYTES = 216

home = Path(__file__).absolute().parent
source = home.parents[1]
if len(sys.argv) not in (5, 6) or (len(sys.argv) == 6 and sys.argv[5] not in ("controls", "sustained", "erasure")):
    raise SystemExit(f'usage: {sys.argv[0]} CLI KERNEL UBLK_MODULE|builtin NEW_OUTPUT_DIRECTORY [controls|sustained|erasure]')
cli, kernel, dest = (Path(sys.argv[n]).resolve() for n in (1, 2, 4))
controls = sys.argv[5:] == ["controls"]
sustained = sys.argv[5:] == ["sustained"]
erasure = sys.argv[5:] == ["erasure"]
ublk = None if sys.argv[3] == 'builtin' else Path(sys.argv[3]).resolve(strict=True)
power = runpy.run_path(str(source / 'validation/power-cut/run.py'))
assert shutil.disk_usage(dest.parent).free > (3 << 30)
dest.mkdir(mode=0o700)


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


with tempfile.TemporaryDirectory(dir=dest) as d:
    stage = Path(d)
    bins = {cli: 'bin/tidefsctl', Path('/bin/busybox'): 'bin/busybox', Path('/usr/bin/jq'): 'bin/jq'}
    files = {home / 'init-survivor': 'init', **bins}
    if ublk is not None:
        files[ublk] = 'ublk.ko'
    for binary in bins:
        for path in power['elf_runtime_paths'](binary):
            target = str(path.relative_to('/'))
            assert target.split('/')[0] not in ('dev', 'proc', 'sys')
            files[path] = target
    for src, name in files.items():
        path = stage / name
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, path)
        path.chmod(0o755)
    (stage / 'bin/sh').symlink_to('busybox')
    for name in ('dev', 'proc', 'sys', 'root', 'mnt', 'tmp', 'var', 'run'):
        (stage / name).mkdir()
    (stage / 'test-key').write_text(secrets.token_hex(32))
    sp.run(['cc', '-std=c11', '-O2', '-Werror', '-Wall', '-Wextra', '-static',
            source / 'validation/sustained-mirror-zvol/consumer.c', '-o', stage / 'bin/consumer'],
           check=True, timeout=30)
    sp.run(['cc', '-shared', '-fPIC', '-O2', '-Werror', '-Wall', '-Wextra',
            source / 'validation/power-cut/checkpoint-cut.c', '-ldl', '-pthread',
            '-o', stage / 'checkpoint-cut.so'], check=True, timeout=30)
    names = ['./' + str(path.relative_to(stage)) for path in sorted(stage.rglob('*'))]
    with (dest / 'boot.cpio').open('xb') as archive:
        sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=stage,
               input=('\0'.join(names) + '\0').encode(), stdout=archive, check=True, timeout=45)
    sp.run(['gzip', '-1', dest / 'boot.cpio'], check=True, timeout=45)

print('CLI/kernel/ublk:', digest(cli), digest(kernel), digest(ublk) if ublk else 'builtin', flush=True)


def disk(path):
    with path.open('xb') as file:
        file.truncate(256 << 20)


def boot(place, mode, a, *members, **checks):
    profile = 'survivor_sustained=1' if sustained else 'survivor_erasure=1' if erasure else ''
    argv = power['guest_command'](kernel, dest / 'boot.cpio.gz', mode, a, members, kvm=True,
                                  extra_cmdline=profile)
    timeout = 1500 if sustained and mode == 'write-acked' else 420
    return power['run_guest'](argv, place, mode, timeout, **checks)


left, right = dest / 'left.raw', dest / 'right.raw'
disk(left)
disk(right)
boot(dest, 'seed', left, right, expect=('M2:survivor-seed',))
# Raw receipt slots in the disposable test image, not recovery authority.
choice_offsets = (282624, 286720, 290816)


def choices(path):
    with path.open('rb') as file:
        return [os.pread(file.fileno(), RAW_CHOICE_BYTES, offset) for offset in choice_offsets]

prior = {path: choices(path) for path in (left, right)}
for normal_a, normal_b, witness in prior.values():
    assert len(normal_a) == RAW_CHOICE_BYTES and any(normal_a[8:16]) and normal_a == normal_b == witness
if erasure:
    ack = dest / 'acknowledged'
    ack.mkdir()
    backings = [ack / path.name for path in (left, right)]
    for original, member in zip((left, right), backings, strict=True):
        sp.run(['cp', '--sparse=always', original, member], check=True, timeout=30)
    boot(ack, 'write-acked', *backings, cut_when=('M2:mirror-one-acknowledged',))

if controls or sustained:
    ack = dest / 'acknowledged'
    ack.mkdir()
    ack_members = tuple(ack / path.name for path in (left, right))
    for original, member in zip((left, right), ack_members, strict=True):
        sp.run(['cp', '--sparse=always', original, member], check=True, timeout=30)
    count = 12288 if sustained else 64
    boot(ack, 'write-acked', *ack_members, cut_when=(f'M2:mirror-durable-writes {count} ',))
    snapshot_marker = 'M2:survivor-acknowledged-and-empty-snapshot-exact'
    markers = ('M2:mirror-check-exact pages=16384',)
    if sustained:
        # A fresh seed has the empty generation-1 inventory. The cut must
        # have a selected, nonempty checkpoint on each original member.
        for path in (left, right):
            with path.open('rb') as image:
                empty = b'TFRAWSEL' + (1).to_bytes(8, 'little') + bytes(8)
                if any(os.pread(image.fileno(), len(empty), offset) != empty for offset in (274432, 278528)):
                    raise RuntimeError(f'{path}: seed inventory not empty')
        epochs = [power['verify_inventory_selectors'](path)[0] for path in ack_members]
        if epochs[0] != epochs[1]:
            raise RuntimeError(f'mirror selected inventory generations disagree: {epochs}')
        print(f'M2:survivor-inventory-advanced from generation 1 to {epochs}', flush=True)
        markers += ('M2:mirror-seed-check-exact pages=16384',)
        snapshot_marker = 'M2:survivor-sustained-and-seeded-snapshot-exact'
    for member, old in zip(ack_members, prior.values(), strict=True):
        current = choices(member)
        assert current == [current[0]] * 3 and current[0] != old[0]
        survivor_hash = digest(member)
        loc = ack / member.stem
        loc.mkdir()
        boot(loc, 'inspect', member, expect=('M2:survivor-inspect',))
        assert digest(member) == survivor_hash
        candidate = loc / 'replacement.raw'
        disk(candidate)
        boot(loc, 'rebuild-acked', member, candidate, expect=('M2:survivor-rebuild-acked',))
        boot(loc, 'check-acked', member, candidate, expect=(*markers, snapshot_marker))
        member.unlink()
        candidate.unlink()
    print('M2:acknowledged-mirror-rebuilt-from-either-member', flush=True)
    if sustained:
        sys.exit(0)

boot(dest, 'write', left, right, cut_when=('M2:prepare-sync-issued',
     'M2:mixed-mirror-both-pairs-synced ', 'M2:mixed-all-prepared-before-selector '),
     forbid=('M2:prepare-unexpected-ack', 'M2:mirror-one-acknowledged'))
for path, before in prior.items():
    after = choices(path)
    number = lambda prefix: int.from_bytes(prefix[:8], 'little')
    assert len(after[2]) == RAW_CHOICE_BYTES and after[:2] == before[:2]
    assert number(after[2]) == number(before[2]) + 1 and number(after[2][8:]) > number(before[2][8:])
    print(path.name, 'prior gen/birth', number(before[2]), number(before[2][8:]),
          'prepared gen/birth', number(after[2]), number(after[2][8:]), flush=True)


if erasure:
    for original, committed in zip((left, right), backings, strict=True):
        prepared, selected = choices(original), choices(committed)
        assert len(selected[0]) == RAW_CHOICE_BYTES and selected == [selected[0]] * 3
        assert selected[0] == prepared[2] and selected[0] != prepared[0]
        for history, member in (('prepared', original), ('acknowledged', committed)):
            before = choices(member)
            for slot in (0, 1):
                loc = dest / f'{member.stem}-{history}-erase-{slot}'
                loc.mkdir()
                survivor, candidate = loc / 'survivor.raw', loc / 'replacement.raw'
                sp.run(['cp', '--sparse=always', member, survivor], check=True, timeout=30)
                with survivor.open('r+b') as image:
                    assert os.pwrite(image.fileno(), bytes(RAW_CHOICE_BYTES), choice_offsets[slot]) == RAW_CHOICE_BYTES
                    os.fsync(image.fileno())
                after = before.copy()
                after[slot] = bytes(RAW_CHOICE_BYTES)
                assert choices(survivor) == after
                survivor_hash = digest(survivor)
                boot(loc, 'inspect', survivor, expect=('M2:survivor-inspect',))
                assert digest(survivor) == survivor_hash, f'{loc.name}: inspection changed survivor'
                disk(candidate)
                boot(loc, 'rebuild-acked', survivor, candidate, expect=('M2:survivor-rebuild-acked',))
                if history == 'prepared':
                    boot(loc, 'check', survivor, candidate, expect=('M2:mirror-seed-check-exact pages=16384',
                         'M2:survivor-seeded-snapshot-exact'))
                else:
                    boot(loc, 'check-acked', survivor, candidate, expect=('M2:mirror-check-one-exact pages=16384',
                         'M2:survivor-seeded-snapshot-exact'))
                print(f'M2:survivor-single-erasure-exact {loc.name}', flush=True)
                survivor.unlink()
                candidate.unlink()
    sys.exit(0)


def framed_root(path, *, birth=None, key=None, at=False):
    # These are disposable images. Compare exact framed payload bytes in
    # the test only; the running Pool decides which receipt is authority.
    found = []
    with path.open('rb') as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as media:
        offset = 0
        while (offset := media.find(b'VLOSREC1', offset)) != -1:
            header = media[offset:offset + 96]
            offset += 8
            if len(header) != 96 or header[15] or (key is not None and header[56:88] != key):
                continue
            num = int.from_bytes(header[16:24], 'little')
            if birth is not None and num != birth:
                continue
            length = int.from_bytes(header[24:32], 'little')
            if not (18 <= length <= 2 << 20):
                continue
            start = offset - 8 + 96
            body = media[start:start + length]
            if len(body) != length or body[:10] not in (b'TFSPOOL1\x02\x00', b'TFSPOOL1\x03\x00'):
                continue
            found.append((num, header[56:88], body, start) if at else (num, header[56:88], body))
    assert found, (path, birth, key)
    return max(found)


for side, original in (('left', left), ('right', right)):
    loc = dest / side
    loc.mkdir()
    survivor, candidate = loc / 'survivor.raw', loc / 'candidate.raw'
    shutil.copyfile(original, survivor)
    before = digest(survivor)
    boot(loc, 'inspect', survivor, expect=('M2:survivor-inspect',))
    assert digest(survivor) == before, f'{side}: read-only inspection changed survivor'
    disk(candidate)
    previous_choices = choices(survivor)
    num = lambda raw: int.from_bytes(raw[8:16], 'little')
    previous_birth, key, previous_root = framed_root(survivor, birth=num(previous_choices[0]) - 1)
    shadow_birth, _, shadow_root = framed_root(survivor, key=key)
    assert shadow_birth == num(previous_choices[2]) - 1 > previous_birth and shadow_root != previous_root
    if controls:
        boot(loc, 'replace-restore', survivor, candidate,
             cut_when=('M2:restore-cut-issued', 'M2:fuse-root-payload-durable '),
             forbid=('M2:interrupted-rebuild-unexpected-completion',))
        assert choices(survivor) == [previous_choices[0]] * 3
        assert all(choice[8:16] == bytes(8) for choice in choices(candidate))
        corrected_birth, _, corrected_root = framed_root(survivor, key=key)
        assert corrected_birth > shadow_birth and corrected_root == previous_root
        assert framed_root(candidate, key=key)[2] == previous_root
        print(side, 'before replacement selection: prior root restored at', corrected_birth,
              'shadowed', shadow_birth, flush=True)
        restored_hash = digest(survivor)
        boot(loc, 'inspect-pending', survivor, expect=('M2:survivor-inspect-pending',))
        assert digest(survivor) == restored_hash
        boot(loc, 'resume', survivor, candidate, expect=('M2:survivor-resume',))
        boot(loc, 'check', survivor, candidate, expect=('M2:mirror-seed-check-exact pages=16384',
             'M2:survivor-predecessor-and-empty-snapshot-exact'))
        survivor.unlink()
        candidate.unlink()
        continue
    mode = 'replace-cut' if side == 'left' else 'replace-cut-candidate'
    boot(loc, mode, survivor, candidate,
         cut_when=('M2:interrupted-rebuild-issued', 'M2:mixed-first-member-selected '),
         forbid=('M2:interrupted-rebuild-unexpected-completion',))
    after_choices = choices(survivor)
    old = previous_choices[0]
    candidate_choices = choices(candidate)
    if side == 'left':
        selected = [choice for choice in after_choices[:2] if choice != old]
        assert len(selected) == 1 and after_choices[2] == selected[0]
        assert int.from_bytes(selected[0][:8], 'little') == int.from_bytes(old[:8], 'little') + 1
        assert all(choice[8:16] == bytes(8) for choice in candidate_choices)
    else:
        assert after_choices == [old] * 3
        selected = [choice for choice in candidate_choices[:2] if any(choice[8:16])]
        assert len(selected) == 1 and candidate_choices[2] == selected[0]
        assert int.from_bytes(selected[0][:8], 'little') == 1
    print(side, 'first receipt selected on', 'survivor' if side == 'left' else 'candidate',
          'birth', num(selected[0]), flush=True)
    corrected_birth, _, corrected_root = framed_root(survivor, key=key)
    assert corrected_birth > shadow_birth and corrected_root == previous_root
    assert framed_root(candidate, key=key)[2] == previous_root
    print(side, 'source restored birth', corrected_birth, 'shadowed', shadow_birth,
          'split source generation', int.from_bytes(selected[0][:8], 'little'), 'old birth', num(previous_choices[0]), flush=True)
    refused = loc / 'refused'
    refused.mkdir()
    bad_source, bad_candidate = refused / 'survivor.raw', refused / 'candidate.raw'
    for clean, test in ((survivor, bad_source), (candidate, bad_candidate)):
        shutil.copyfile(clean, test)
    birth, _, body, start = framed_root(bad_candidate, key=key, at=True)
    assert body == previous_root and len(body) > 32
    with bad_candidate.open('r+b', buffering=0) as media:
        assert os.pread(media.fileno(), 1, start + 32) == body[32:33]
        assert os.pwrite(media.fileno(), bytes([body[32] ^ 1]), start + 32) == 1
        os.fsync(media.fileno())
    assert choices(bad_source) == after_choices and choices(bad_candidate) == candidate_choices
    print(side, 'corrupted candidate canonical root birth', birth, 'at byte', start + 32, flush=True)
    boot(refused, 'refuse', bad_source, bad_candidate, cut_when=('M2:survivor-refuse',))
    final_source = choices(bad_source)
    # Recovery may repair the duplicate copy of the already chosen source.
    assert final_source == after_choices or (side == 'left' and final_source == [selected[0]] * 3)
    final_candidate = choices(bad_candidate)
    assert final_candidate == candidate_choices or (side == 'right' and final_candidate == [selected[0]] * 3)
    boot(refused, 'inspect-pending', bad_source, expect=('M2:survivor-inspect-pending',))
    assert framed_root(bad_source, key=key)[2] == previous_root
    assert framed_root(bad_candidate, key=key)[2] == body[:32] + bytes([body[32] ^ 1]) + body[33:]
    boot(loc, 'resume', survivor, candidate, expect=('M2:survivor-resume',))
    boot(loc, 'check', survivor, candidate, expect=('M2:mirror-seed-check-exact pages=16384',
         'M2:survivor-predecessor-and-empty-snapshot-exact'))
    survivor.unlink()
    candidate.unlink()
print('M2:both-restored-roots-retried-before-any-selection' if controls else
      'M2:both-corrupt-roots-refused-and-untouched-controls-retried', flush=True)
