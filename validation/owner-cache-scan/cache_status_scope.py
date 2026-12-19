#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check one-shot Pool status across a local owner socket in a private /run."""

import argparse
import concurrent.futures
import json
from pathlib import Path
import socket
import subprocess
import tempfile


POOL = 'scope-fixture'
UUID = '42' * 16
CACHE_FLAGS = {
    'cache': {'cache_only': {'type': 'bool', 'value': True}},
    'activity': {'cache_only': {'type': 'bool', 'value': True},
                 'activity_only': {'type': 'bool', 'value': True}},
    'full': {},
}
ARGS = {'cache': ['--cache-only'], 'activity': ['--cache-activity-only'], 'full': []}


def reply(listener, mode, report):
    # Name discovery and the exact route each probe the socket before dispatch.
    for _ in range(3):
        connection, _ = listener.accept()
        with connection, connection.makefile('rb') as request:
            connection.settimeout(4)
            line = request.readline(4096)
            if not line:
                continue
            frame = json.loads(line)
            assert frame['command'] == 'pool_status' and frame['output'] == 'machine_json', frame
            assert frame['pool'] == POOL and frame['pool_uuid'] == UUID, frame
            assert frame['args'] == CACHE_FLAGS[mode], frame
            response = {'version': 1, 'exit_code': 0,
                        'body': {'kind': 'machine_json', 'value': json.dumps(report)}}
            connection.sendall(json.dumps(response).encode() + b'\n')
            return
    raise AssertionError('no status request received')


def exercise(cli, mode, fields, accepted, stock):
    report = {'pool_name': POOL, 'pool_uuid': UUID, 'state': 'Active',
              'fixture_row': 'do not publish on refusal', **fields}
    with tempfile.TemporaryDirectory(prefix='scope-', dir='/run/tidefs') as scratch:
        endpoint = Path(scratch) / 'owner.sock'
        manifest = Path('/run/tidefs/pools') / UUID
        manifest.mkdir(parents=True, exist_ok=True)
        (manifest / 'owner.json').write_text(json.dumps({
            'pool_name': POOL, 'pool_uuid': UUID, 'socket_path': str(endpoint),
        }))
        with socket.socket(socket.AF_UNIX) as listener, concurrent.futures.ThreadPoolExecutor(1) as tasks:
            listener.bind(str(endpoint))
            listener.listen(4)
            listener.settimeout(4)
            server = tasks.submit(reply, listener, mode, report)
            result = subprocess.run([cli, 'pool', 'status', POOL, '--json', *ARGS[mode]],
                                    capture_output=True, timeout=7, check=False)
            server.result(timeout=5)
    payload = json.loads(result.stdout)
    if stock or accepted:
        assert result.returncode == 0 and not result.stderr, result
        assert all(payload[key] == value for key, value in report.items()), payload
    else:
        assert result.returncode != 0 and not result.stderr, result
        assert payload['ok'] is False and payload['pool_uuid'] == UUID, payload
        assert 'requested cache activity-only report' in payload['error'], payload
        assert not ({'fixture_row', 'state', 'cache_only', 'activity_only'} & payload.keys()), payload
    return 'report' if stock or accepted else 'refusal'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('--stock', action='store_true', help='require the old wrong-scope acceptance')
    args = parser.parse_args()
    runtime = Path('/run/tidefs')
    if not __debug__ or not Path('/run').is_mount() or not runtime.is_dir() or any(runtime.iterdir()):
        parser.error('run with assertions enabled in a new private /run with empty /run/tidefs')
    cli = args.tidefsctl.resolve(strict=True)
    results = {}
    for mode, fields, accepted in (
        ('activity', {'cache_only': True}, False),
        ('activity', {'cache_only': True, 'activity_only': False}, False),
        ('activity', {'cache_only': True, 'activity_only': 'true'}, False),
        ('activity', {'cache_only': True, 'activity_only': True}, True),
        ('cache', {'cache_only': True}, True),
        ('full', {}, True),
    ):
        results[f'{mode}:{fields!r}'] = exercise(cli, mode, fields, accepted, args.stock)
    print(json.dumps(results, indent=2))


if __name__ == '__main__':
    main()
