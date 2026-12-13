# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count authenticated read work on one or two named ublk queues without ptrace."""
import argparse
from contextlib import contextmanager, nullcontext
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import signal
import subprocess

spec = importlib.util.spec_from_file_location('shared', Path(__file__).with_name('shared.py'))
shared = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shared)
fixture, block, command = shared.fixture, shared.block, shared.command

# These names must exist in the exact ELF being tested. Do not silently
# infer an inlined phase from a caller or count aliases at the same address twice.
PHASES = {
    'backend': '::PoolVolumeBackend as tidefs_block_volume_adapter_daemon::storage_backend::BlockVolumeStorageBackend>::read_blocks',
    'owner_lock': '::storage_backend::lock_pool_runtime',
    'owner_slow': 'std::sys::sync::mutex::futex::Mutex::lock_contended',
    'map': 'tidefs_pool_runtime::PreparedVolumeMapRead::read_with_release',
    'payload': 'tidefs_pool_runtime::PreparedLocalVolumeRead::read_with_release',
    'verify': 'tidefs_local_object_store::store::verify_stored_record_tail',
}
READ_PHASES = ('guarded_or_other', 'map', 'payload')
CLASSIFY = '''
    $bucket = 0;
    if (@start[tid, "map"]) { $bucket = 1; }
    if (@start[tid, "payload"]) { $bucket = 2; }
'''


def probe_source(cli, server):
    symbols = command('nm', '--demangle', '--defined-only', cli).splitlines()
    code = [f'''
interval:ms:100 /!@ready/ {{ @ready = 1; printf("profile-ready\\n"); }}
tracepoint:syscalls:sys_enter_preadv,tracepoint:syscalls:sys_enter_preadv2
/pid == {os.getpid()}/ {{ @calls["client"] = count(); }}
tracepoint:syscalls:sys_enter_pread64 /pid == {server} && @start[tid, "backend"]/ {{
    @io_start[tid] = nsecs;
    @io_size[tid] = args.count;
}}
tracepoint:syscalls:sys_exit_pread64 /pid == {server} && @io_start[tid]/ {{
    {CLASSIFY}
    if (args.ret != (int64)@io_size[tid]) {{ @short_read = count(); }}
    @preads[$bucket] = count();
    @bytes[$bucket] = sum(@io_size[tid]);
    @pread_ns[$bucket] = sum(nsecs - @io_start[tid]);
    delete(@io_start[tid]);
    delete(@io_size[tid]);
}}
tracepoint:syscalls:sys_exit_preadv /pid == {server} && @start[tid, "backend"]/ {{
    {CLASSIFY}
    if (args.ret <= 0) {{ @short_read = count(); }}
    @vector_calls[$bucket] = count();
    @vector_bytes[$bucket] = sum(args.ret);
}}
''']
    for phase, name in PHASES.items():
        addresses = {int(line.split()[0], 16) for line in symbols if line.endswith(name)}
        if len(addresses) != 1:
            raise RuntimeError(f'{phase}: expected one symbol address for {name}, got {addresses}')
        address = addresses.pop()
        predicate = '' if phase == 'backend' else ' && @start[tid, "backend"]'
        if phase == 'owner_slow':
            predicate += ' && @start[tid, "owner_lock"]'
        split = CLASSIFY + '''
    @verify_calls[$bucket] = count();
    @verify_ns[$bucket] = sum(nsecs - @start[tid, "verify"]);
''' if phase == 'verify' else ''
        code.append(f'''
uprobe:{cli}:{address:#x} /pid == {server}{predicate}/ {{
    if (@start[tid, "{phase}"]) {{ @nested = count(); }}
    @start[tid, "{phase}"] = nsecs;
}}
uretprobe:{cli}:{address:#x} /pid == {server} && @start[tid, "{phase}"]/ {{
    @calls["{phase}"] = count();
    @ns["{phase}"] = sum(nsecs - @start[tid, "{phase}"]);
    {split}
    delete(@start[tid, "{phase}"]);
}}
''')
    code.append('END { clear(@ready); }\n')
    return ''.join(code)


@contextmanager
def profile(cli, server, work, tag):
    script = work / f'{tag}.bt'
    script.write_text(probe_source(cli, server))
    log, errors = work / f'{tag}.jsonl', work / f'{tag}.stderr'
    with log.open('xb') as fd, errors.open('xb') as err:
        child = subprocess.Popen(['bpftrace', '-q', '-B', 'none', '-f', 'json', script],
                                 stdin=subprocess.DEVNULL, stdout=fd, stderr=err)
    try:
        def ready():
            assert child.poll() is None, errors.read_text()
            return 'profile-ready' in log.read_text()

        block.wait_for(ready, errors.read_text)
        yield log
        child.send_signal(signal.SIGINT)
        assert child.wait(timeout=10) == 0, errors.read_text()
        assert not errors.read_text().strip(), errors.read_text()
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=10)


def summarize(log, requests):
    maps = {}
    for line in log.read_text().splitlines():
        if not line.strip():
            continue
        event = json.loads(line)
        if event['type'] == 'map':
            for name, value in event['data'].items():
                assert name not in maps, name
                maps[name] = value
    assert not any(maps.get(name) for name in ('@nested', '@short_read', '@start', '@io_start', '@io_size')), maps
    calls = maps['@calls']
    assert calls['client'] == calls['backend'] == requests, calls
    assert all(calls[phase] >= requests for phase in ('owner_lock', 'map', 'payload', 'verify')), calls
    assert set(maps['@preads']) == set(maps['@bytes']) == set(maps['@pread_ns']), maps
    keys = set(maps['@preads'])
    assert {'1', '2'} <= keys <= {'0', '1', '2'}, maps
    assert set(maps['@verify_calls']) == set(maps['@verify_ns']) == keys, maps
    assert sum(maps['@verify_calls'].values()) == calls['verify'], maps

    def named_buckets(name):
        return {READ_PHASES[int(k)]: v for k, v in maps[name].items()}

    def mean_us(values):
        return {k: v / (requests * 1000) for k, v in values.items()}

    return dict(observed_requests=requests, phase_calls=calls,
                mean_phase_us_per_request=mean_us(maps['@ns']),
                pread_calls=named_buckets('@preads'), pread_bytes=named_buckets('@bytes'),
                mean_pread_us_per_request=mean_us(named_buckets('@pread_ns')),
                preadv_calls=named_buckets('@vector_calls') if '@vector_calls' in maps else {},
                preadv_transferred_bytes=named_buckets('@vector_bytes') if '@vector_bytes' in maps else {},
                verify_calls=named_buckets('@verify_calls'),
                mean_verify_us_per_request=mean_us(named_buckets('@verify_ns')))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--samples', type=int, default=1024)
    parser.add_argument('--no-udev', action='store_true')
    opts = parser.parse_args()
    assert 1 <= opts.samples <= fixture.SAMPLES
    cli, work = opts.cli.resolve(strict=True), opts.scratch.resolve()
    assert all(c.isascii() and (c.isalnum() or c in '/_.-') for c in str(cli)), cli
    assert os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and not block.ublk_present()
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    stat = os.statvfs(work.parent)
    assert stat.f_bavail * stat.f_frsize >= fixture.MEMBER
    assert command('sha256sum', cli).split()[0] == opts.sha256 and 'LD_PRELOAD' not in os.environ
    work.mkdir(mode=0o700)
    print(opts.sha256, command('uname', '-r'), command('bpftrace', '--version'), sep='\n', flush=True)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    pool = 'tfsphase' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    payloads = shared.working_set()
    with fixture.loop_device(work / 'named.img', settle=not opts.no_udev) as member:
        shared.seed_named(cli, pool, member, work, *payloads)
        for readers in (1, 2):
            for arm in ('plain-before', 'profile', 'plain-after'):
                tag = f'{readers}-{arm}'
                with shared.named_devices(cli, pool, member, work, tag, readers) as (disks, pid):
                    before = fixture.loop_reads(member)
                    error = None
                    try:
                        observer = profile(cli, pid, work, tag) if arm == 'profile' else nullcontext()
                        with observer as log:
                            row = shared.measure(disks, payloads, opts.samples)
                        if log is not None:
                            row.update(summarize(log, readers * (opts.samples + len(payloads[0]) // shared.REQUEST)))
                    except Exception as exc:
                        error = exc  # Drain the exports before reporting an observation failure.
                    after = fixture.loop_reads(member)
                if error is not None:
                    raise error
                print(json.dumps(dict(row, arm=arm, readers=readers,
                                      loop_reads_including_warmup=after[0] - before[0])), flush=True)
    assert not block.ublk_present() and not command('losetup', '-j', work / 'named.img')


if __name__ == '__main__':
    main()
