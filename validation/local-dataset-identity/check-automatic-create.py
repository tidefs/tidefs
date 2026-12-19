#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check that a mounted owner validates dataset creation before editing paths."""
import argparse
import json
from pathlib import Path
import socket
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, mounted, require_private_runtime


def string(value):
    return {'type': 'string', 'value': value}


def inventory(pool):
    report = json.loads(pool.ctl('dataset', 'list', '--pool', pool.name, '--json'))
    return {entry['name']: (entry['id'], entry['mountpoint']) for entry in report['items']}


def create(endpoint, pool_name, uuid, path, *, mount=True, placement=False, **overrides):
    parent, _, leaf = path.rpartition('/')
    props = []
    if placement:
        props.append({'type': 'object', 'value': {
            'key': string('layout.placement'), 'value': string('single'),
        }})
    request = {
        'version': 1, 'command': 'dataset_create', 'pool': pool_name, 'pool_uuid': uuid,
        'output': 'machine_json', 'args': {
            'type': string('filesystem'), 'target': string(f'{pool_name}/{path}'),
            'name': string(leaf), 'parent': string(parent or 'root'),
            'sync': string('local'), 'mount': {'type': 'bool', 'value': mount},
            'properties': {'type': 'array', 'value': props}, **overrides,
        },
    }
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(8)
        stream.connect(endpoint)
        with stream.makefile('rwb') as io:
            io.write(json.dumps(request).encode() + b'\n')
            io.flush()
            return json.loads(io.readline(64 << 10))


def check(pool):
    uuid = pool.status()['pool_uuid'].replace('-', '')
    manifest, = (Path('/run/tidefs/pools') / uuid).glob('*.json')
    endpoint = json.loads(manifest.read_text())['socket_path']
    initial = inventory(pool)
    failures = []
    for path, opts, status, reason in (
        ('detached', {'mount': False, 'placement': True}, 1, 'unsupported property key: layout.placement'),
        ('bare', {'placement': True}, 1, 'unsupported property key: layout.placement'),
        ('root/nested', {'placement': True}, 1, 'unsupported property key: layout.placement'),
        ('wrong-name', {'name': string('another')}, 2, 'target does not match pool, parent and name'),
    ):
        target = pool.mnt / path
        check_path = target.parent if '/' in path else target
        assert not check_path.exists(), path
        reply = create(endpoint, pool.name, uuid, path, **opts)
        assert reply['exit_code'] == status and reason in str(reply), reply
        assert inventory(pool) == initial and not mounted(target), path
        if check_path.exists():
            failures.append(path)
        print(f'{path}: refused; catalog unchanged; path created={check_path.exists()}', flush=True)

    nonempty = pool.mnt / 'nonempty'
    nonempty.mkdir()
    payload = nonempty / 'kept'
    payload.write_bytes(b'untouched')
    reply = create(endpoint, pool.name, uuid, 'nonempty')
    assert reply['exit_code'] == 1 and 'must be an empty directory' in str(reply), reply
    assert inventory(pool) == initial and payload.read_bytes() == b'untouched'

    assert not failures, f'refused requests changed the namespace: {failures}'
    for path, mount in [('bare', True), ('root/nested', True), ('detached', False)]:
        reply = create(endpoint, pool.name, uuid, path, mount=mount)
        assert reply['exit_code'] == 0, reply
        receipt = json.loads(reply['body']['value'])
        name = f'{pool.name}/{path}'
        mountpoint = str(pool.mnt / path) if mount else None
        assert (receipt['name'], receipt.get('mountpoint')) == (path, mountpoint), receipt
        assert inventory(pool)[name] == (receipt['id'], mountpoint), receipt
        assert mounted(pool.mnt / path) == mount, path
    expected = inventory(pool)
    pool.export()
    pool.mount('readonly-reopen', '--read-only')
    assert inventory(pool) == expected, (inventory(pool), expected)
    pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='auto-create-', dir=args.scratch.resolve(strict=True)) as work:
        pool = Pool(args.tidefsctl.resolve(strict=True), Path(work) / 'pool', b'c')
        try:
            pool.seed()
            pool.mount('live')
            check(pool)
        finally:
            pool.close()
