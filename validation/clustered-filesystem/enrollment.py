#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check real filesystem voter enrollment, exact journal reopen and local fencing."""
import argparse
import json
import os
from pathlib import Path

from seed import DATA, FS, POOL, Lab, durable, fingerprint, require


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('work', type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    os.umask(0o077)
    args.work.mkdir()
    lab = Lab(args.cli, args.work)

    def enroll(number, journal, root, *, create=False, refusal=None):
        member, common = lab.member(number)
        before = None if create and not refusal else fingerprint(member)
        command = ['cluster', 'filesystem-enroll', f'{POOL}/{FS}', *common,
                   '--root', root, '--slot', '1', '--state-dir', journal]
        if create:
            command.append('--create')
        result = lab.run(*command, check=False)
        if before is not None:
            require(fingerprint(member) == before, 'failed or read-only enrollment changed member')
        message = result.stderr.decode(errors='replace')
        if refusal:
            require(result.returncode == 1 and not result.stdout and refusal in message,
                    f'expected {refusal}: {result.returncode} {result.stdout!r} {message}')
            return None
        require(result.returncode == 0, message)
        report = json.loads(result.stdout)
        require(report['pool_id'] == POOL and report['dataset_id'] == FS and report['slot'] == 1,
                'wrong enrollment report')
        return report

    for number in (1, 2):
        lab.init(number)
        with lab.mounted(number) as mount:
            durable(mount / 'source', DATA)
    root = lab.seed(1)
    require(root == lab.seed(2), 'substitution fixture needs an equivalent seed')
    first, second, absent = (args.work / name for name in ('journal-a', 'journal-b', 'absent'))
    enroll(1, absent, '12' * 32, create=True, refusal='FilesystemBindingMismatch')
    require(not absent.exists(), 'wrong seed created a journal')
    bound = enroll(1, first, root, create=True)
    enroll(2, second, root, create=True)
    require(bound == enroll(1, first, root), 'cold reopen selected a different root')
    enroll(1, second, root, refusal='FilesystemBindingMismatch')
    enroll(1, absent, root, refusal='No such file')
    enroll(1, absent, root, create=True, refusal='FilesystemVoterBound')
    require(not absent.exists(), 'bound member was assigned a new journal')

    member, common = lab.member(1)
    before = fingerprint(member)
    mount = args.work / 'refused'
    mount.mkdir()
    for flag in ('--read-only', '--canonical-edit'):
        result = lab.run('pool', 'mount', POOL, mount, *common, '--filesystem', FS, flag, check=False)
        require(result.returncode == 1 and b'FilesystemVoterBound' in result.stderr
                and not mount.is_mount(), f'local mount did not refuse: {result.stderr!r}')
    require(fingerprint(member) == before, 'ordinary operation changed the bound member')
    print('exact cold journal reopen; stale seed, missing/substituted journal and local FUSE refused')


if __name__ == '__main__':
    main()
