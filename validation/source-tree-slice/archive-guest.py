# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the source-tree checks inside the networkless archive guest."""
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import stat
import sys


def load(name):
    spec = spec_from_file_location(name, Path(__file__).with_name(name + '.py'))
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    action, *args = sys.argv[1:]
    check = load('check')
    root = Path('/mnt')
    if action == 'extract':
        archive, budget = args
        assert root.is_mount() and archive == '/dev/vdb' and budget in ('600', '1500')
        return check.extract_tree(Path(archive), root, budget_seconds=int(budget))
    work = Path(__file__).resolve().parent
    assert os.geteuid() == os.getegid() == 0
    objects = json.loads((work / 'first.json').read_text())
    assert objects
    check.validate_tree(objects)
    if action == 'sync-cut':
        pid, member_path = args
        member = Path(member_path).resolve(strict=True)
        assert int(pid) > 1 and member == Path('/dev/vda1') and root.is_mount()
        assert stat.S_ISBLK(member.stat().st_mode)
        assert Path('/sys/block/vda/serial').read_text().strip() == 'tidefs-qa-crash'
        assert Path('/sys/block/vda/vda1/size').read_text().strip() == '25161728'
        fd = check.open_cut_target(int(pid), Path('/bin/tidefsctl'), member, root)
        try:
            check.sync_tree(root, objects, fd)
        finally:
            os.close(fd)
        return 0
    stat_check = load('verify-inode-stat')
    expected = json.loads((work / 'inode-stat.json').read_text())
    assert expected.keys() == objects.keys()
    assert all(row[0] == objects[name][0] for name, row in expected.items())
    if action == 'probe':
        assert callable(check.open_cut_target) and callable(check.sync_tree)
        print('QA archive checker ready', flush=True)
        return 0
    assert root.is_mount()
    if action == 'before-sync':
        print(json.dumps(stat_check.check_stat(root, expected, action)), flush=True)
    elif action == 'verify':
        for i in (1, 2):
            check.phase(f'names-{i}', lambda: check.verify_names(root, objects))
            check.phase(f'lstat-{i}', lambda: check.verify_stats(root, objects))
            print(json.dumps(stat_check.check_stat(root, expected, f'reopen-{i}')), flush=True)
            check.phase(f'read-{i}', lambda: check.verify_bytes(root, objects))
    else:
        raise ValueError(action)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
