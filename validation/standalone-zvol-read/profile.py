# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute exact warm standalone ublk reads without instrumenting TideFS."""
import argparse
import contextlib
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import random
import signal
import subprocess

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


# Resolve the exact ELF symbols, not offsets from a different build. Inlined
# functions are intentionally not inferred from their callers' timings.
FUNCTIONS = {
    'backend': 'BlockVolumeStorageBackend>::read_blocks',
    'prepare': 'PoolVolume::prepare_local_export_block_read',
    'map': 'tidefs_pool_runtime::lookup_volume_map',
    'leaf': 'tidefs_pool_runtime::volume_leaf_spans',
    'plan': 'Pool::prepare_member_reads_by_digest',
    'raw_record': 'LocalObjectStore::read_raw_record_with_header',
    'raw_verify': 'tidefs_local_object_store::store::verify_stored_record_tail',
}


def probe_program(cli, client, server):
    symbols = fixture.command('nm', '--no-demangle', '--defined-only', cli).splitlines()
    names = fixture.command('nm', '--demangle', '--defined-only', cli).splitlines()
    assert len(symbols) == len(names)
    program = [f'''
interval:ms:200 /!@ready/ {{ @ready = 1; printf("profile-ready\\n"); }}
tracepoint:syscalls:sys_enter_preadv,tracepoint:syscalls:sys_enter_preadv2
/pid == {client}/ {{ @request = nsecs; }}
tracepoint:syscalls:sys_exit_preadv,tracepoint:syscalls:sys_exit_preadv2
/pid == {client} && @request/ {{
    @calls["client"] = count(); @ns["client"] = sum(nsecs - @request);
    @request = 0;
}}
tracepoint:syscalls:sys_enter_pread64 /pid == {server} && @backend[tid]/ {{
    @io_started[tid] = nsecs; @io_size[tid] = args.count;
}}
tracepoint:syscalls:sys_exit_pread64 /pid == {server} && @io_started[tid]/ {{
    $size = @io_size[tid];
    @pread_calls[$size] = count(); @pread_ns[$size] = sum(nsecs - @io_started[tid]);
    if (args.ret != (int64)$size) {{ @short_pread = count(); }}
    delete(@io_started[tid]); delete(@io_size[tid]);
}}
''']
    for label, suffix in FUNCTIONS.items():
        found = [i for i, line in enumerate(names) if line.endswith(suffix)
                 and (label != 'backend' or '::PoolVolumeBackend as ' in line)]
        assert len(found) == 1, (suffix, found)
        address, kind, symbol = symbols[found[0]].split()
        assert names[found[0]].startswith(f'{address} {kind} '), (suffix, symbol)
        address = f'{int(address, 16):#x}'
        program.append(f'''
uprobe:{cli}:{address} /pid == {server} && @request/ {{ @{label}[tid] = nsecs; }}
uretprobe:{cli}:{address} /pid == {server} && @{label}[tid]/ {{
    @calls["{label}"] = count(); @ns["{label}"] = sum(nsecs - @{label}[tid]);
    delete(@{label}[tid]);
}}
''')
    return ''.join(program)


@contextlib.contextmanager
def probe(cli, server, work):
    script = work / 'named.bt'
    script.write_text(probe_program(cli, os.getpid(), server))
    log = work / 'bpftrace.jsonl'
    errors = work / 'bpftrace.stderr'
    with log.open('xb') as fd, errors.open('xb') as err:
        # The client syscall probes and the server uprobes observe different
        # processes. Filter them in the script, not with a global PID option.
        child = subprocess.Popen(['bpftrace', '-q', '-B', 'none', '-f', 'json', script],
                                 stdin=subprocess.DEVNULL, stdout=fd, stderr=err)
    try:
        def ready():
            if child.poll() is not None:
                raise RuntimeError(errors.read_text())
            return 'profile-ready' in log.read_text()

        fixture.block.wait_for(ready, errors.read_text)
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
    assert maps.get('@short_pread', 0) == 0, maps
    calls = maps['@calls']
    assert calls == dict.fromkeys(('client', *FUNCTIONS), requests) | {'raw_verify': 7 * requests}, calls
    reads = maps['@pread_calls']
    assert reads == {str(size): count * requests for size, count in
                     ((96, 1), (334, 1), (493, 4), (842, 1), (65664, 1))}, reads
    print(json.dumps(dict(calls=calls, mean_us_per_request={
        name: elapsed / (requests * 1000) for name, elapsed in maps['@ns'].items()
    }, pread_calls=reads, pread_mean_us_per_request={
        size: elapsed / (requests * 1000) for size, elapsed in maps['@pread_ns'].items()
    })), flush=True)


def run(cli, work, samples):
    pool = 'tfsprofile' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    target = f'{pool}/read'
    data = random.Random(20261210).randbytes(fixture.PAYLOAD)
    rng = random.Random(301)
    offsets = [rng.randrange(0, len(data), fixture.REQUEST) for _ in range(samples)]
    with fixture.loop_device(work / 'named.img') as device:
        fixture.command(cli, 'pool', 'create', pool, '--no-mount', '--devices', device)
        fixture.command(cli, 'volume', 'create', target, '--size', str(fixture.VOLUME), '--devices', device)
        attach = [cli, 'block', 'attach', target, '--devices', device, '--queue-depth', '8']
        with fixture.block.attach(attach, work / 'seed.log') as disk:
            fixture.block.seed(disk, data)

        for arm in ('plain-before', 'profile', 'plain-after'):
            args = attach
            probe_error = None
            if arm == 'profile':
                pid_file = work / 'server.pid'
                args = ['sh', '-ec', 'printf "%s\\n" "$$" > "$1"; shift; exec "$@"',
                        'profile-carrier', pid_file, *attach]
            with fixture.block.attach(args, work / f'{arm}.log') as disk:
                before = fixture.loop_reads(device)
                if arm == 'profile':
                    try:
                        server = int(pid_file.read_text())
                        assert Path(f'/proc/{server}/exe').resolve(strict=True) == cli
                        with probe(cli, server, work) as log:
                            row = fixture.block.measure(disk, data, fixture.REQUEST, offsets)
                        summarize(log, samples + len(data) // fixture.REQUEST)
                    except Exception as error:
                        probe_error = error  # Detach cleanly before reporting a failed probe.
                else:
                    row = fixture.block.measure(disk, data, fixture.REQUEST, offsets)
                after = fixture.loop_reads(device)
            if probe_error is not None:
                raise probe_error
            print(json.dumps(dict(arm=arm, loop_reads=after[0] - before[0], **row)), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--samples', type=int, default=8192)
    opts = parser.parse_args()
    assert 1 <= opts.samples <= fixture.SAMPLES
    assert os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and not fixture.block.ublk_present()
    cli, work = opts.cli.resolve(strict=True), opts.scratch.resolve()
    assert all(c.isascii() and (c.isalnum() or c in '/_.-') for c in str(cli)), cli
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha256
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    stat = os.statvfs(work.parent)
    assert stat.f_bavail * stat.f_frsize >= fixture.MEMBER
    assert 'LD_PRELOAD' not in os.environ
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    work.mkdir(mode=0o700)
    print(opts.sha256, fixture.command('uname', '-r'), fixture.command('bpftrace', '--version'), sep='\n')
    run(cli, work, opts.samples)
    assert not fixture.block.ublk_present() and not fixture.command('losetup', '-j', work / 'named.img')


if __name__ == '__main__':
    main()
