#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute exact buffered reads on a disposable guest with tracefs."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack, nullcontext
import json
import os
from pathlib import Path
import random
import re
import signal
from statistics import median
import subprocess as sp
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

TRACEFS = Path('/sys/kernel/tracing')
PAGE, REGION, COUNT = 4096, 128 << 10, 128
SYMBOLS = {
    # For the reference x86-64 build, the adapter receives the inode in RDX.
    'dispatch': ('p', r'FuseVfsAdapter as fuser::Filesystem>::read$', ' ino=%dx:u64'),
    'handoff': ('p', r'FuseVfsAdapter::start_host_pinned_read$', ''),
    'plan': ('p', r'content::MemberReadPlan::prepare_for_open$', ''),
    'payload': ('p', r'content::MemberReadPlan::read$', ''),
    'payload_done': ('r', r'content::MemberReadPlan::read$', ''),
}
PAYLOAD_SYMBOLS = {
    'raw_verify': ('p', r'store::RawRecordTail::into_verified_record$', ''),
    'raw_verify_done': ('r', r'store::RawRecordTail::into_verified_record$', ''),
}
TRANSFER_EVENTS = ('sys_enter_pread64', 'sys_exit_pread64', 'sys_enter_preadv', 'sys_exit_preadv')
LINE = re.compile(r'^\s*.*?-(\d+)\s+\[\d+\].*? (\d+)\.(\d{6}): (.*)$')
SYSCALL = re.compile(r'^sys_(pread64|preadv)(?:\((.*)\)| -> (0x[0-9a-f]+))$')
FUSE = re.compile(r'connection (\d+) req (\d+) (.*)')


def append(path, text):
    fd = os.open(path, os.O_WRONLY | os.O_APPEND)
    try:
        data = (text + '\n').encode()
        assert os.write(fd, data) == len(data)
    finally:
        os.close(fd)


def symbols(cli, probes):
    offsets = {}
    loads = [line.split()[1:6] for line in sp.check_output(['readelf', '-lW', cli], text=True).splitlines()
             if line.lstrip().startswith('LOAD ')]
    rows = sp.check_output(['nm', '-anC', cli], text=True).splitlines()
    for name, (_, suffix, _) in probes.items():
        [address] = [int(line.split()[0], 16) for line in rows if re.search(suffix, line)]
        [(start, addr)] = [(int(start, 16), int(addr, 16)) for start, addr, _, size, _ in loads
                           if 0 <= address - int(addr, 16) < int(size, 16)]
        offsets[name] = start + address - addr
    return offsets


@contextmanager
def trace(cli, payload_stages):
    assert cli.is_absolute() and not any(c.isspace() or c == ':' for c in str(cli))
    assert os.uname().machine == 'x86_64', 'dispatch probe uses this build’s inode argument'
    group = f'tidefs_read_{os.getpid()}'
    probes = (SYMBOLS | PAYLOAD_SYMBOLS) if payload_stages else SYMBOLS
    names = symbols(cli, probes)
    instance = TRACEFS / 'instances' / group
    dynamic = TRACEFS / 'uprobe_events'
    instance.mkdir()
    with ExitStack() as cleanup:
        cleanup.callback(instance.rmdir)
        (instance / 'tracing_on').write_text('0\n')
        (instance / 'trace_clock').write_text('mono\n')
        (instance / 'buffer_size_kb').write_text('256\n')
        for name, (probe, _, args) in probes.items():
            append(dynamic, f'{probe}:{group}/{name} {cli}:0x{names[name]:x}{args}')
            cleanup.callback(append, dynamic, f'-:{group}/{name}')
        events = [f'{group}/{name}' for name in probes]
        if payload_stages:
            events.extend(f'syscalls/{name}' for name in TRANSFER_EVENTS)
        events.extend(('fuse/fuse_request_send', 'fuse/fuse_request_end'))
        for event in events:
            enabled = instance / 'events' / event / 'enable'
            enabled.write_text('1\n')
            cleanup.callback(enabled.write_text, '0\n')
        (instance / 'events/fuse/fuse_request_send/filter').write_text('opcode == 15\n')
        yield instance


def events(instance):
    for stats in instance.glob('per_cpu/cpu*/stats'):
        for line in stats.read_text().splitlines():
            key, _, count = line.partition(':')
            if key in ('overrun', 'commit overrun', 'dropped events'):
                assert int(count) == 0, (stats, line)
    rows = []
    for line in (instance / 'trace').read_text().splitlines():
        if line.startswith('#') or not line.strip():
            continue
        m = LINE.match(line)
        assert m, line
        tid, sec, usec = map(int, m.groups()[:3])
        data = m[4]
        if call := SYSCALL.fullmatch(data):
            syscall, entry, result = call.groups()
            name, args = (f'sys_enter_{syscall}', entry) if result is None else (f'sys_exit_{syscall}', result)
        else:
            name, args = data.split(': ', 1)
        rows.append((sec * 1_000_000 + usec, tid, name, args))
    return sorted(rows, key=lambda row: row[0])


def one_turn(turns, name, tid, begin, end):
    [(stamp, _, args)] = [t for t in turns[name] if t[1] == tid and begin <= t[0] <= end]
    return stamp, args


def payload_intervals(turns, tid, begin, end, member_fds, expected_payload):
    transfer, data_args = one_turn(turns, 'sys_enter_preadv', tid, begin, end)
    transfer_done, n = one_turn(turns, 'sys_exit_preadv', tid, transfer, end)
    verify, _ = one_turn(turns, 'raw_verify', tid, transfer_done, end)
    verified, _ = one_turn(turns, 'raw_verify_done', tid, verify, end)
    receipt, receipt_args = one_turn(turns, 'sys_enter_pread64', tid, verified, end)
    receipt_done, m = one_turn(turns, 'sys_exit_pread64', tid, receipt, end)
    for args in (data_args, receipt_args):
        fd = re.search(r'\bfd: ((?:0x)?[0-9a-f]+)', args)
        assert fd and int(fd[1], 0) in member_fds, (args, member_fds)
    assert int(n, 16) == expected_payload + 268 and int(m, 16) == 493, (n, m)
    # Placement verification is inlined in the reference binary. Report
    # the whole interval before the receipt reread, not an isolated digest.
    return dict(payload_setup=transfer - begin,
                member_payload_syscall=transfer_done - transfer,
                frame_header=verify - transfer_done,
                raw_frame_verify=verified - verify,
                placement_and_receipt_setup=receipt - verified,
                member_receipt_syscall=receipt_done - receipt,
                receipt_check_and_assembly=end - receipt_done)


def attribute(rows, requests, member_fds=(), expected_payload=None):
    sends, ends, turns = [], {}, {}
    for stamp, tid, name, args in rows:
        if name.startswith('fuse_request_'):
            m = FUSE.match(args)
            assert m, args
            conn, num, rest = m.groups()
            key = (conn, num)
            if name == 'fuse_request_send':
                sends.append((stamp, tid, key))
            else:
                assert key not in ends, key
                ends[key] = (stamp, tid, rest)
        else:
            turns.setdefault(name, []).append((stamp, tid, args))

    used = set()
    output = {'warm': [], 'scan': [], 'scan_inline': []}
    for kind, samples in requests.items():
        for tid, ino, begin_ns, end_ns in samples:
            begin, end = begin_ns // 1000, end_ns // 1000
            # Both readers issue one pread at a time. Join the send in that
            # caller’s time window to completion by kernel connection and ID.
            [(send, _, key)] = [s for s in sends if s[1] == tid and begin <= s[0] <= end]
            assert key not in used, key
            used.add(key)
            finish, responder, result = ends[key]
            assert result.endswith('error 0') and send <= finish <= end, (key, result, send, finish, end)
            [(dispatch, owner, _)] = [t for t in turns['dispatch'] if send <= t[0] <= finish
                                      and int(t[2].rsplit('ino=', 1)[1], 0) == ino]
            chain = dict(client_to_send=send - begin, send_to_dispatch=dispatch - send,
                         completion_to_client=end - finish, total=(end_ns - begin_ns) / 1000)
            if kind == 'scan' and responder != owner:
                [(handoff, _, _)] = [t for t in turns['handoff'] if t[1] == owner and dispatch <= t[0] <= finish]
                [(plan, _, _)] = [t for t in turns['plan'] if t[1] == responder and handoff <= t[0] <= finish]
                [(payload, _, _)] = [t for t in turns['payload'] if t[1] == responder and plan <= t[0] <= finish]
                [(done, _, _)] = [t for t in turns['payload_done'] if t[1] == responder and payload <= t[0] <= finish]
                if expected_payload is not None:
                    chain.update(payload_intervals(turns, responder, payload, done, member_fds, expected_payload))
                chain.update(dispatch_to_handoff=handoff - dispatch, handoff_to_worker=plan - handoff,
                             manifest_plan=payload - plan, verified_payload=done - payload,
                             worker_finish_to_completion=finish - done)
            else:
                assert owner == responder, (owner, responder)
                chain['dispatch_to_completion'] = finish - dispatch
            bucket = 'scan_inline' if kind == 'scan' and responder == owner else kind
            output[bucket].append(chain)
    assert len({key[0] for key in used}) == 1
    assert len(sends) == len(used), (len(sends), len(used))
    assert len(turns['dispatch']) == len(used)
    return output


def measure(pool, body, offsets, instance, expected_payload=None, *, deny_credit=False, isolated=False):
    assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
    requests = {'warm': [], 'scan': []}
    turn = None if isolated else threading.Barrier(2, timeout=15)
    with ExitStack() as stack:
        cold = stack.enter_context((pool.mnt / 'cold').open('rb', buffering=0)).fileno()
        hot = stack.enter_context(pool.file.open('rb', buffering=0)).fileno()
        for fd in (cold, hot):
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        assert os.pread(hot, PAGE, 0) == pool.payload
        before = pool.activity()

        def reads(kind, fd, offsets, data):
            tid, ino = threading.get_native_id(), os.fstat(fd).st_ino
            try:
                for at in offsets:
                    if kind == 'warm':
                        os.posix_fadvise(fd, 0, PAGE, os.POSIX_FADV_DONTNEED)
                    if turn:
                        turn.wait()
                    begin = time.monotonic_ns()
                    got = os.pread(fd, PAGE, at)
                    end = time.monotonic_ns()
                    assert got == data[at:at + PAGE]
                    requests[kind].append((tid, ino, begin, end))
            except BaseException:
                if turn:
                    turn.abort()
                raise

        if instance:
            (instance / 'trace').write_text('\n')
            (instance / 'tracing_on').write_text('1\n')
        try:
            started = time.monotonic_ns()
            if isolated:
                reads('scan', cold, offsets, body)
            else:
                with ThreadPoolExecutor(max_workers=2) as threads:
                    jobs = (threads.submit(reads, 'scan', cold, offsets, body),
                            threads.submit(reads, 'warm', hot, [0] * len(offsets), pool.payload))
                    for job in jobs:
                        job.result()
            elapsed = time.monotonic_ns() - started
        finally:
            if instance:
                (instance / 'tracing_on').write_text('0\n')
        after = pool.status()
        activity = after['mounted_read_cache']['activity']
        assert activity['hits'] - before['hits'] == (0 if isolated else len(offsets)), activity
        assert activity['misses'] - before['misses'] == len(offsets), activity
        deferred = activity['fixed_reads_deferred'] - before['fixed_reads_deferred']
        refusals = activity['fixed_reads_inline_pool_credit'] - before['fixed_reads_inline_pool_credit']
        if isolated:
            assert not (deferred or refusals), activity
        elif deny_credit:
            assert not deferred and 0 < refusals <= len(offsets), activity
        else:
            assert not refusals and 0 < deferred <= len(offsets), activity
        assert activity['fills'] == before['fills'], activity
        manifest = after['mounted_direct_manifest_cache']['pool']
        filled = int(deferred > 0)
        assert (manifest['fills'], manifest['hits'], manifest['misses']) == (filled, deferred - filled, filled), manifest
        assert os.pread(cold, PAGE, len(body) - 97) == body[-97:]
        assert os.pread(cold, PAGE, len(body)) == b''
        member_fds = set()
        if expected_payload is not None and instance:
            # The pinned open view owns a separate member description.
            # Sample it before closing the client's file descriptors.
            member_fds = {int(fd.name) for fd in Path('/proc', str(pool.owner.pid), 'fd').iterdir()
                          if fd.is_symlink() and fd.resolve() == pool.member}
            assert member_fds, pool.member
    if instance:
        spans = attribute(events(instance), requests, member_fds, expected_payload)
        assert len(spans['scan']) == deferred and len(spans['scan_inline']) == len(offsets) - deferred
    else:
        spans = {kind: [dict(total=(end - begin) / 1000) for _, _, begin, end in samples]
                 for kind, samples in requests.items()}
    result = dict(elapsed_ms=elapsed / 1e6, deferred=deferred, spans=spans)
    if deny_credit:
        result['pool_credit_refusals'] = refusals
    return result


def main(args):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE and 1 <= args.rounds <= 12
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    body = random.Random(421).randbytes(COUNT * REGION)
    with tempfile.TemporaryDirectory(prefix='mixed-read-stages-', dir=args.scratch) as root, ExitStack() as stack:
        pools = {}
        for width in (32, 128):
            pool = Pool(args.cli, Path(root) / str(width), b's')
            stack.callback(pool.close)
            pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(width << 10)
            pool.payload = random.Random(420).randbytes(3600)
            pool.seed()
            pool.mount('populate')
            with (pool.mnt / 'cold').open('xb', buffering=0) as writer:
                for at in range(0, len(body), 1 << 20):
                    buf = body[at:at + (1 << 20)]
                    assert writer.write(buf) == len(buf)
                os.fsync(writer.fileno())
            pool.export()
            del pool.env['TIDEFS_CONTENT_CHUNK_SIZE']
            pools[width] = pool
        if args.compare:
            # Both builds import the same media. Reverse the order every round.
            arms = [('before', args.cli, False), ('after', args.compare, False)]
        elif args.worker_credit:
            arms = [('admitted', args.cli, False), ('no-credit', args.cli, False)]
        else:
            # A fresh instance per traced batch prevents old requests from joining.
            arms = [('plain', args.cli, False), ('traced', args.cli, True)]
        for seq in range(args.rounds):
            order = list(range(COUNT))
            random.Random(422 + seq).shuffle(order)
            offsets = [i * REGION + PAGE for i in order]
            for width in ((32, 128) if seq % 2 == 0 else (128, 32)):
                for label, cli, traced in (arms if seq % 2 == 0 else reversed(arms)):
                    pool = pools[width]
                    pool.cli = cli
                    deny_credit = label == 'no-credit'
                    pool.mount(f'{seq}-{label}', '--read-only',
                               '--active-worker-limit', '1' if deny_credit else '3')
                    try:
                        with trace(cli, args.payload_stages) if traced else nullcontext() as instance:
                            expected = width << 10 if args.payload_stages else None
                            result = measure(pool, body, offsets, instance, expected,
                                             deny_credit=deny_credit, isolated=args.isolated)
                    finally:
                        pool.export()
                    if not args.samples:
                        result['spans'] = {kind: {k: round(median(s[k] for s in spans), 2) for k in spans[0]}
                                           for kind, spans in result['spans'].items() if spans}
                    arm = dict(build=label) if args.compare else {}
                    if args.worker_credit:
                        arm['worker_credit'] = label
                    print(json.dumps(dict(width_kib=width, traced=traced, round=seq, **arm, **result)), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--rounds', type=int, default=4)
    p.add_argument('--samples', action='store_true', help='report per-read times instead of medians')
    mode = p.add_mutually_exclusive_group()
    mode.add_argument('--payload-stages', action='store_true', help='split worker payload time by transfer and verification')
    mode.add_argument('--compare', type=Path, help='run an untraced comparison on the same media')
    mode.add_argument('--worker-credit', action='store_true', help='compare optional worker credit without tracing')
    p.add_argument('--isolated', action='store_true', help='compare scans without an owner warm reader')
    args = p.parse_args()
    if args.isolated and not args.compare:
        p.error('--isolated requires --compare')
    args.cli = args.cli.resolve(strict=True)
    if args.compare:
        args.compare = args.compare.resolve(strict=True)
    args.scratch = args.scratch.resolve(strict=True)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    main(args)
