#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check watch behavior against scripted live-owner protocol replies."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import socket
import subprocess as sp

from cache_lifecycle import scan

POOL = 'watch-fixture'
UUID = '42' * 16
STATUS = {'kind': 'owner_busy', 'command': 'pool', 'operation': 'status', 'retryable': True}


def refusal(detail, exit_code=1):
    value = {'message': 'fixture status refusal', 'machine_json': json.dumps(detail)}
    return {'version': 1, 'exit_code': exit_code, 'body': {'kind': 'error', 'value': value}}


def sample(import_id, hits):
    value = dict(pool_name=POOL, pool_uuid=UUID, cache_only=True, activity_only=True,
                 mounted_read_cache=dict(import_id=import_id, activity=None if hits is None else dict(hits=hits)))
    return {'version': 1, 'exit_code': 0, 'body': {'kind': 'machine_json', 'value': json.dumps(value)}}


def serve(cli, replies, *, close_output=False, manifest_id=None):
    registry = Path('/run/tidefs/pools')
    row = registry / UUID
    endpoint = row / 'owner.sock'
    manifest = row / 'owner.json'
    with ExitStack() as stack:
        registry.mkdir(mode=0o700)
        stack.callback(registry.rmdir)
        row.mkdir(mode=0o700)
        stack.callback(row.rmdir)
        listener = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
        listener.bind(str(endpoint))
        stack.callback(endpoint.unlink)
        listener.listen()
        listener.settimeout(3)
        record = dict(pool_name=POOL, pool_uuid=UUID, socket_path=str(endpoint))
        if manifest_id is not None:
            record['cache_import_id'] = manifest_id
        manifest.write_text(json.dumps(record))
        stack.callback(manifest.unlink)

        with sp.Popen([cli, 'pool', 'status', POOL, '--cache-activity-only', '--json', '--watch-ms', '60'],
                      stdout=sp.PIPE, stderr=sp.PIPE, text=True) as watch:
            try:
                # Name lookup and exact-UUID manifest lookup each probe reachability.
                for _ in range(2):
                    with listener.accept()[0] as probe:
                        probe.settimeout(3)
                        assert not probe.recv(1), 'expected a reachability probe'
                if close_output:
                    watch.stdout.close()
                for response in replies:
                    try:
                        conn, _ = listener.accept()
                    except TimeoutError:
                        if watch.poll() is not None:
                            out, err = watch.communicate()
                            raise AssertionError(('watch stopped before the next poll', watch.returncode, out, err))
                        raise
                    with conn, conn.makefile('rb') as request:
                        conn.settimeout(3)
                        received = json.loads(request.readline(8192))
                        assert (received['version'], received['command'], received['output']) == (
                            1, 'pool_status', 'machine_json'), received
                        assert (received['pool'], received['pool_uuid']) == (POOL, UUID), received
                        assert received['args'] == {
                            name: {'type': 'bool', 'value': True} for name in ('activity_only', 'cache_only')
                        }, received
                        conn.sendall((json.dumps(response) + '\n').encode())
                if close_output:
                    assert watch.wait(timeout=3) == 0, watch.stderr.read()
                    return
                listener.close()
                out, err = watch.communicate(timeout=6)
                assert watch.returncode == 1, (out, err, watch.returncode)
                return list(map(json.loads, out.splitlines())), err
            finally:
                if watch.poll() is None:
                    watch.kill()


def run(cli, control):
    scan.require_private_runtime()
    busy = refusal(STATUS)
    rows, err = serve(cli, [busy, sample('second', 2)], manifest_id='first')
    if control:
        assert [r['mounted_read_cache']['import_id'] for r in rows] == ['second'], (rows, err)
        assert rows[0]['cache_watch']['skipped_owner_busy'] == 1, rows
        print(json.dumps(dict(replacement_before_first_sample_emitted=True)))
        return
    assert not rows and 'live Pool cache import changed' in err, (rows, err)

    rows, err = serve(cli, [busy, sample('first', None), sample('second', 2)], manifest_id='first')
    assert 'live Pool cache import changed' in err, (rows, err)
    assert [r['mounted_read_cache'] for r in rows] == [{'import_id': 'first', 'activity': None}], rows
    assert rows[0]['cache_watch']['skipped_owner_busy'] == 1, rows

    # Older manifests still pin the first validated reply rather than a refusal.
    rows, err = serve(cli, [busy, sample('first', 1), busy, busy, sample('first', 4),
                            sample('first', None), busy, sample('second', 2)])
    assert 'live Pool cache import changed' in err, (rows, err)
    assert [r['mounted_read_cache'] for r in rows] == [
        {'import_id': 'first', 'activity': {'hits': 1}},
        {'import_id': 'first', 'activity': {'hits': 4}},
        {'import_id': 'first', 'activity': None},
    ], rows
    assert all(r['pool_uuid'] == UUID and r['pool_name'] == POOL for r in rows), rows
    first, resumed, partial = (r['cache_watch'] for r in rows)
    for timing, skipped in zip((first, resumed, partial), (1, 3, 3)):
        assert (timing['skipped_owner_busy'], timing['skipped_queue_full']) == (skipped, 0), timing
        assert set(timing) == {'elapsed_ns', 'poll_ns', 'skipped_owner_busy', 'skipped_queue_full'}, timing
        assert all(type(value) is int for value in timing.values()), timing
        assert 0 < timing['poll_ns'] <= timing['elapsed_ns'], timing
    elapsed = resumed['elapsed_ns'] - first['elapsed_ns']
    # Two skipped 60 ms polls; leave room for reply-time differences.
    assert elapsed >= 150_000_000, (first, resumed)

    for rejected in (refusal(STATUS | {'retryable': False}), refusal(STATUS | {'operation': 'import'}),
                     refusal(STATUS | {'command': 'device'}), refusal(STATUS, exit_code=2),
                     refusal('owner_busy')):
        rows, err = serve(cli, [rejected])
        assert not rows and 'fixture status refusal' in err, (rows, err)
    serve(cli, [busy], close_output=True)
    print(json.dumps(dict(busy_polls_skipped=4, visible_owner_busy=[1, 3, 3], samples=3, successor_refused=True,
                          replacement_before_first_sample_refused=True, discovered_import_partial_accepted=True,
                          other_errors_refused=5, closed_pipe_while_busy=True, observed_watch_gap_ns=elapsed)))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('--control', action='store_true')
    args = parser.parse_args()
    assert __debug__
    run(args.cli.resolve(strict=True), args.control)
