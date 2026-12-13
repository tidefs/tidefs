# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import collections
import hashlib
import json
from pathlib import Path
import random
import re
import stat
import sys


def load_fixture(path):
    rows = []
    lines = path.read_text().splitlines()
    assert lines[0].startswith('# '), path
    for line in lines[1:]:
        name, order, size, digest, accepted = line.split('\t')
        assert re.fullmatch(r'marker|[0-9]{2}/[0-9]{2}[abc]', name), name
        assert re.fullmatch(r'[0-9a-f]{64}', digest), digest
        assert 0 <= int(accepted) <= int(size), name
        rows.append((name, int(order), int(size), digest, int(accepted)))
    assert len(rows) == len({row[0] for row in rows}) == 217
    assert sorted(row[1] for row in rows) == list(range(217))
    return rows


def describe(root):
    result = []
    def walk(path):
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode):
            record = ['dir', str(path.relative_to(root)), stat.S_IMODE(info.st_mode)]
            result.append(record)
            for child in path.iterdir():
                walk(child)
        elif stat.S_ISREG(info.st_mode):
            with path.open('rb') as f:
                digest = hashlib.file_digest(f, 'sha256').hexdigest()
            result.append(['file', str(path.relative_to(root)), stat.S_IMODE(info.st_mode), info.st_size, digest])
        else:
            raise ValueError(f'not a fixture file or directory: {path}')
    walk(root)
    return result

def seed(root):
    r = random.Random(7702)
    root.mkdir()
    root.chmod(0o755)
    (root / 'marker').write_text('tidefs-077-fixture\n', encoding='ascii')
    for i in range(72):
        suite = root / f'{i // 6:02}'
        suite.mkdir(mode=0o755, exist_ok=True)
        suite.chmod(0o755)
        for tag, size in [('a', 1+29*i), ('b', 4194304 + 97*i), ('c', 17003+13*i)]:
            with (suite / f'{i:02}{tag}').open('xb') as f:
                while size:
                    n = min(size, 1 << 20)
                    f.write(r.randbytes(n))
                    size -= n


def create(rows, temp, original, replacement):
    seed(temp)
    translate = bytes(b ^ 0xA7 for b in range(256))

    def mode(name):
        return 0o644 if name == 'marker' or int(name[-3:-1]) % 2 == 0 else 0o640

    dirs = [('dir', name, 0o755) for name in ['.', *(f'{i:02}' for i in range(12))]]
    for dest, ordered in ((original, rows), (replacement, sorted(rows, key=lambda row: row[1]))):
        dest.mkdir()
        dest.chmod(0o755)
        expected = dirs.copy()
        for name, _, size, digest, _ in ordered:
            target = dest / name
            if not target.parent.exists():
                target.parent.mkdir()
                target.parent.chmod(0o755)
            with (temp / name).open('rb') as src, target.open('xb') as out:
                replaced = hashlib.sha256()
                while block := src.read(1 << 20):
                    if dest == replacement:
                        block = block.translate(translate)
                        replaced.update(block)
                    out.write(block)
            target.chmod(mode(name))
            expected.append(('file', name, mode(name), size,
                             digest if dest == original else replaced.hexdigest()))
        if sorted(map(tuple, describe(dest))) != sorted(expected):
            raise ValueError(f'fixture source bytes or permissions differ: {dest}')
    print('fixture source matches 230 paths per copy', flush=True)


def verify(rows, work, original, replacement):
    def roster(path):
        rows = list(map(json.loads, path.read_text().splitlines()))
        result = dict(rows)
        assert len(result) == len(rows) == 231, path
        return result

    before, after, synced, cold = (roster(work / f'{phase}.tree') for phase in
                                  ('first', 'warm', 'warm-after-fsync', 'cold'))
    assert set(before) == set(after) and after == synced == cold
    assert 'system.posix_acl_default' in before['.']['xattrs']
    assert all('system.posix_acl_access' in row['xattrs'] for name, row in before.items() if name != '.')
    meta = ('inode', 'mode', 'uid', 'gid', 'nlink', 'xattrs')
    for name, record in before.items():
        assert tuple(record[k] for k in meta) == tuple(after[name][k] for k in meta), name
        if 'size' not in record:
            assert record['nlink'] == 2 + sum('size' not in d and rel != name and str(Path(rel).parent) == name for rel, d in before.items()), name
    files = {name: record for name, record in after.items() if 'size' in record}
    assert set(files) == {'modules/' + str(p.relative_to(original)) for p in original.rglob('*') if p.is_file()}

    # Dense fixture, synchronous GNU cp write path. If an alternative transfer or
    # offset change actually succeeds, this sequential-write oracle must reject it.
    def accepted(phase, source, image):
        prefix = f'{work}/scratch/subdir/'
        opens, total, refused = {}, collections.Counter(), collections.Counter()
        quote = re.escape(prefix)
        opened = re.compile(r'^\S+ openat\(.*>?, "[^"]+", O_WRONLY[^)]*\) = (\d+)<'+quote+r'([^>]+)>$')
        write = re.compile(r'^\S+ write\((\d+)<'+quote+r'([^>]+)>, .*?, (\d+)\) = (-?\d+)(?: (\w+) .*)?$')
        close = re.compile(r'^\S+ close\((\d+)<'+quote+r'([^>]+)>\) = 0$')
        touched = {}
        for line in (work / f'copy-{phase}.trace').read_text().splitlines():
            if prefix not in line and f'{work}/scratch/subdir>' not in line:
                continue
            if m := opened.fullmatch(line):
                fd, name = m.groups()
                assert name in files and fd not in opens and name not in touched, line
                assert (phase == 1 and "O_CREAT|O_EXCL" in line) or (phase == 2 and "O_WRONLY|O_TRUNC)" in line), line
                touched[name] = None
                opens[fd] = name
            elif m := write.fullmatch(line):
                fd, name, asked, rc, errno = m.groups()
                assert opens.get(fd) == name and not refused[name], line
                rc, asked = int(rc), int(asked)
                if rc == -1:
                    assert errno == 'ENOSPC', line
                    refused[name] += 1
                else:
                    assert 0 < rc <= asked, line
                    total[name] += rc
            elif m := close.fullmatch(line):
                fd, name = m.groups()
                assert opens.pop(fd) == name, line
            elif re.search(r' openat2?\(.*O_WRONLY', line):
                raise AssertionError(line)
            elif prefix in line and re.search(r' (?:unlink(?:at)?|pwrite(?:64|v|v2)?|writev|sendfile|splice|copy_file_range|fallocate|ftruncate|lseek|write|close)\(', line):
                # cp does probe copy_file_range; our source and destination
                # are different carriers, so a failed probe contributes nothing.
                assert re.search(r' copy_file_range\(.* = -1 (EXDEV|ENOSYS|EOPNOTSUPP|EINVAL) ', line), line
        expected_order = rows if phase == 1 else sorted(rows, key=lambda row: row[1])
        assert not opens and list(touched) == ['modules/' + row[0] for row in expected_order]
        assert refused, phase
        full = set()
        for name in sorted(files):
            path = source / name.removeprefix('modules/')
            length = total[name]
            st = path.stat()
            assert st.st_blocks*512 >= st.st_size, name
            assert image[name]['size'] == length <= st.st_size, name
            with path.open('rb') as inp:
                h = hashlib.sha256()
                left = length
                while left:
                    block = inp.read(min(left, 1 << 20)); assert block
                    h.update(block); left -= len(block)
            assert image[name]['data'] == h.hexdigest(), name
            if length == st.st_size:
                full.add(name)
        print(f'pass {phase}: {len(full)} complete files; {sum(total.values())} acknowledged bytes exact; {sum(refused.values())} clean data refusals')
        return full

    first = accepted(1, original, before)
    reference = {'modules/' + name: size for name, _, _, _, size in rows}
    assert reference.keys() == files.keys() and sum(reference.values()) == 257357566
    smaller = [(name, size - before[name]['size']) for name, size in reference.items()
               if before[name]['size'] < size]
    print(f'First copy: {len(smaller)} paths below reference, '
          f'{sum(lost for _, lost in smaller)} bytes missing')
    second = accepted(2, replacement, after)
    print('Copy order verified at all 434 destination file opens')
    print(f'originally complete and complete again: {len(first & second)} / {len(first)}')
    short = [(k, before[k]['size'], after[k]['size']) for k in sorted(files) if after[k]['size'] < before[k]['size']]
    print(f'preserved inode, mode, owner/group, ACLs and link counts on {len(before)} paths; cold roster exact')
    print(f'shorter than first copy: {len(short)}; deficit {sum(a-b for _,a,b in short)} bytes')
    raise SystemExit(18 if smaller else 17 if short else 0)


command, fixture, *args = sys.argv[1:]
rows = load_fixture(Path(fixture))
if command == 'create':
    create(rows, *map(Path, args))
elif command == 'verify':
    verify(rows, *map(Path, args))
else:
    raise SystemExit('expected create or verify')
