#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check extracted generic/062 views; optionally exercise a fresh mounted fixture."""
import argparse
import errno
import hashlib
import os
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path


# Canonical row receipts: sorted path<TAB>name<TAB>hex-value LF records from
# the two traversal sections of generic/062.out at the inventory's revision.
RECEIPTS = {
    "physical": (28, "4397eb7ae4b5996ecf22e3ffdf8d1df989ad2671e8ff507fb10431f1401ac5c5"),
    "logical": (30, "7e3f6ac1c8792e0c9f4d8597ab0bbb0767b988f2b80e522a7cbbd8fe3378fd2f"),
}
KINDS = {"reg": "file", "dir": "dir", "lnk": "link", "dev/b": "block", "dev/c": "char", "dev/p": "fifo"}
OPERATIONS = [(0, "set", ""), (0, "set", "babe"), (1, "set", "deadbeef"),
              (2, "set", "deface"), (1, "set", "deaf"), (1, "set", "decade"),
              (1, "set", ""), (1, "set", "cafe"), (1, "remove", "-")]


def execute(*args, **kwargs):
    return subprocess.run(args, check=True, timeout=30, **kwargs)


def oracle(binary, mode):
    return execute(binary, mode, text=True, capture_output=True).stdout.splitlines()


def schedule_expected():
    for path, role in KINDS.items():
        attrs = ["-"] * 6
        for ns, first in [("user", 0), ("trusted", 3)]:
            admitted = ns == "trusted" or role in ("file", "dir")
            for k, op, data in OPERATIONS:
                if admitted:
                    attrs[first + k] = data
                yield "\t".join([path, role, ns, str(k), op, data, "ok" if admitted else "denied", ",".join(attrs)])


keynames=('user.name','user.name2','user.name3','trusted.name','trusted.name2','trusted.name3')


def create_fixture(root):
    root.mkdir()
    (root/'reg').touch()
    (root/'dir').mkdir()
    (root/'lnk').symlink_to('dir')
    (root/'dev').mkdir()
    os.mknod(root/'dev/b',stat.S_IFBLK|0o600,os.makedev(0,0))
    os.mknod(root/'dev/c',stat.S_IFCHR|0o600,os.makedev(1,3))
    os.mkfifo(root/'dev/p')
    (root/'descend/down/here').mkdir(parents=True)
    (root/'here/up/ascend').mkdir(parents=True)
    (root/'descend/and').symlink_to('../here/up')
    for sub,names in [('descend',{'user.1':b'23','user.x':b'yz'}),('here',{'trusted.9':b'87','trusted.a':b'bc'})]:
        for directory,_,_ in os.walk(root/sub):
            for k,v in names.items(): os.setxattr(directory,k,v,follow_symlinks=False)


def assertions(root,extracted):
    stat_types={'file':stat.S_IFREG,'dir':stat.S_IFDIR,'link':stat.S_IFLNK,'block':stat.S_IFBLK,'char':stat.S_IFCHR,'fifo':stat.S_IFIFO}
    for line in extracted:
        filepath,role,ns,key,verb,payload,result,state=line.split('\t')
        path=root/filepath
        assert stat.S_IFMT(path.lstat().st_mode)==stat_types[role]
        key=keynames[int(key)+(3 if ns=='trusted' else 0)]
        try:
            if verb=='set': os.setxattr(path,key,bytes.fromhex(payload),follow_symlinks=False)
            elif verb=='remove': os.removexattr(path,key,follow_symlinks=False)
            else: raise AssertionError(verb)
        except OSError as err:
            assert result=='denied' and err.errno==errno.EPERM,(line,err)
        else: assert result=='ok',line
        expected={k:bytes.fromhex(v) for k,v in zip(keynames,state.split(','),strict=True) if v!='-'}
        names={k for k in os.listxattr(path,follow_symlinks=False) if k.startswith(('user.','trusted.'))}
        assert names==expected.keys(),(line,names,expected)
        for k in keynames:
            try: value=os.getxattr(path,k,follow_symlinks=False)
            except OSError as err:
                assert k not in expected and err.errno==errno.ENODATA,(line,k,err)
            else: assert k in expected and value==expected[k],(line,k,value)


def dump(root, traversal):
    result=execute('getfattr','--absolute-names','-d','-h',traversal,'-R','-m','^(user|trusted)','-e','hex',root,capture_output=True,text=True)
    assert not result.stderr,result.stderr
    values=[]; path=None
    for line in result.stdout.splitlines():
        if line.startswith('# file: '): path=str(Path(line[8:]).relative_to(root))
        elif line:
            name,sep,value=line.partition('=0x')
            assert path is not None and (sep or '=' not in name),(path,line)
            values.append(f'{path}\t{name}\t{value}')
    assert len(set(values))==len(values),values
    return sorted(values),result.stdout


def check_mount(parent, expected, steps):
    with tempfile.TemporaryDirectory(prefix="xfstests-062-", dir=parent) as tmp:
        root = Path(tmp) / "fixture"
        create_fixture(root)
        assertions(root, steps)
        physical, raw_dump = dump(root, "-P")
        assert physical == expected["physical"]
        assert dump(root, "-L")[0] == expected["logical"]

        # Empty values are checked during the row, but not in its final
        # backup. Add one separately to distinguish an empty value from an
        # absent name at the actual restore boundary.
        extra = root / "reg"
        os.setxattr(extra, "user.empty", b"")
        with_empty, control_dump = dump(root, "-P")
        assert with_empty == sorted(physical + ["reg\tuser.empty\t"])
        shutil.rmtree(root)
        create_fixture(root)
        assert dump(root, "-P")[0] != physical and os.listxattr(root / "reg") == []
        for name, data, after in [("original", raw_dump, physical), ("empty", control_dump, with_empty)]:
            with tempfile.TemporaryFile(mode="w+t") as backup:
                backup.write(data)
                backup.seek(0)
                execute("setfattr", "-h", "--restore=-", stdin=backup)
            assert dump(root, "-P")[0] == after
            if name == "original":
                assert dump(root, "-L")[0] == expected["logical"]
        assert os.getxattr(extra, "user.empty") == b""
    print("generic/062: mounted 108 edits/refusals and exact physical/logical restore, including empty control")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("oracle", help="path to extracted check-xattr-restore")
    parser.add_argument("--fixture-directory", type=Path, help="directory on a disposable mount; requires attr tools")
    args = parser.parse_args()
    steps = oracle(args.oracle, "steps")
    assert steps == list(schedule_expected())
    expected = {}
    for mode, restored in [("physical", "restored"), ("logical", "restored-logical")]:
        rows = sorted(oracle(args.oracle, mode))
        count, digest = RECEIPTS[mode]
        assert len(rows) == count and len(set(rows)) == count
        assert hashlib.sha256(("\n".join(rows) + "\n").encode()).hexdigest() == digest
        assert sorted(oracle(args.oracle, restored)) == rows
        expected[mode] = rows
    assert set(expected["logical"]) - set(expected["physical"]) == {
        "descend/and/ascend\ttrusted.9\t3837", "descend/and/ascend\ttrusted.a\t6263"
    }
    print("generic/062: extracted 108 edit states, 28 physical and 30 logical bindings match")
    if args.fixture_directory is not None:
        check_mount(args.fixture_directory.resolve(strict=True), expected, steps)


if __name__ == "__main__":
    main()
