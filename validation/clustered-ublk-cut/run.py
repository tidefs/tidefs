#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the installed clustered ublk CLI on private disks, cutting all voters."""
import argparse
import errno
from collections import Counter
from contextlib import ExitStack
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import selectors
import shutil
import signal
import socket
import subprocess as sp
import tempfile
import time

HERE = Path(__file__).resolve().parent
WRITERS = [str(n) * 32 for n in (1, 2, 3, 4, 5)]
READERS = ['a4' * 16, 'b5' * 16, 'c6' * 16, 'd7' * 16, 'e8' * 16, 'f9' * 16]
SOURCE_SLOT = 2
SECOND_SOURCE = 3
SUCCESSOR_SOURCE = 1
SOURCE_TEST_IP = '192.0.2.22'


def gid(slot, mapped=False):
    if mapped:
        return f'::ffff:192.0.2.{slot}'
    return f'fe80::ff:fe00:c{slot:02x}'


def require(pred, msg):
    if not pred:
        raise RuntimeError(msg)


def quiet(*cmd, **kwargs):
    return sp.run(cmd, check=True, stdout=sp.DEVNULL, **kwargs)


def archive(src, dst):
    names = b'\0'.join(os.fsencode(str(p.relative_to(src))) for p in sorted(src.rglob('*')))
    with dst.open('xb') as f, sp.Popen(['gzip', '-1'], stdin=sp.PIPE, stdout=f) as gz:
        sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc', '--owner=0:0'], cwd=src,
               input=names + b'\0', stdout=gz.stdin, check=True)
        gz.stdin.close()
        require(gz.wait() == 0, 'archive compression failed')


def certificates(out, readers=0):
    # Kept for the distinct filesystem and guest-node fixtures that import it.
    def run(*cmd):
        quiet('openssl', *cmd, cwd=out, stderr=sp.DEVNULL)
    run('req', '-new', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1',
        '-nodes', '-days', '7', '-subj', '/CN=disposable TideFS cut test',
        '-keyout', 'ca.key', '-out', 'ca.pem')
    run('x509', '-in', 'ca.pem', '-outform', 'DER', '-out', 'ca.der')
    for serial, name in enumerate([f'{role}{i}' for role in 'vsw' for i in range(1, 4)] +
                                  ['w4', 'w5'] + [f'r{i}' for i in range(1, readers + 1)], 1):
        run('req', '-new', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1',
            '-nodes', '-subj', f'/CN={name}', '-keyout', 'leaf.pem', '-out', 'leaf.csr')
        (out / 'leaf.ext').write_text(f'subjectAltName=DNS:{name}\nextendedKeyUsage=serverAuth,clientAuth\n')
        run('x509', '-req', '-in', 'leaf.csr', '-CA', 'ca.pem', '-CAkey', 'ca.key',
            '-set_serial', str(serial), '-days', '7', '-extfile', 'leaf.ext', '-outform', 'DER', '-out', f'{name}.der')
        run('pkcs8', '-topk8', '-nocrypt', '-in', 'leaf.pem', '-outform', 'DER', '-out', f'{name}.key')


def block_credentials(cli, out, readers, operator=False, learners=0, replacement=False,
                      expiring_leaves=(), source_client_only=False, stdout_full=False):
    # Each role gets its own request and key. Only the public request goes
    # through the issuer, and only the leaf and the public CA go back.
    def credential(command, bundle, *args):
        cmd = [cli, 'cluster', 'volume-credentials', command, bundle, *args]
        if not stdout_full:
            quiet(*cmd)
            return

        with open('/dev/full', 'wb') as full:
            result = sp.run(cmd, stdout=full, stderr=sp.PIPE, text=True)
        require(result.returncode == 1 and f'credential bundle published at {bundle};' in result.stderr and
                'could not deliver its path to stdout' in result.stderr and 'panicked' not in result.stderr,
                f'{command} did not report its receipt failure: {result.returncode} {result.stderr!r}')
        names = {'init-ca': {'ca.der', 'ca.key'}, 'request': {'request.der', 'private.key'},
                 'issue': {'leaf.der'}}[command]
        require(bundle.stat().st_mode & 0o777 == 0o700 and {p.name for p in bundle.iterdir()} == names,
                f'{command} did not publish the expected owner-only bundle')
        def identity():
            return bundle.stat().st_ino, {
                p.name: (p.stat().st_ino, p.stat().st_mode & 0o777, hashlib.sha256(p.read_bytes()).digest())
                for p in bundle.iterdir()
            }
        before = identity()
        require(all(mode == 0o600 for name, (_, mode, _) in before[1].items() if name.endswith('.key')),
                f'{command} exposed a private key')
        repeat = sp.run(cmd, capture_output=True, text=True)
        require(repeat.returncode == 1 and f'os error {errno.EEXIST}' in repeat.stderr and not repeat.stdout,
                f'{command} did not refuse the existing bundle: {repeat.returncode} {repeat.stderr!r}')
        require(identity() == before, f'{command} retry changed the published bundle')

    offline, hosts = out / 'offline', out / 'hosts'
    for location in (offline, hosts):
        location.mkdir(mode=0o700)
    ca = offline / 'ca'
    credential('init-ca', ca, '--name', 'TideFS isolated block cut', '--days', '7')
    shutil.copyfile(ca / 'ca.der', out / 'ca.der')
    for prefix, role, count in (('v', 'consensus', 3), ('s', 'service', 3),
                                ('w', 'holder', len(WRITERS)), ('r', 'frame-source', readers),
                                ('o', 'operator', int(operator)), ('l', 'consensus', learners),
                                ('ls', 'service', int(replacement))):
        for i in range(1, count + 1):
            name = f'{prefix}{i}'
            cert_role = 'holder' if prefix == 'r' and i % 2 == 0 else role
            if source_client_only and name == 'r1':
                cert_role = 'frame-source-return'
            local = hosts / name
            credential('request', local)
            # The signer gets the public copy, not access to a node directory.
            request = shutil.copyfile(local / 'request.der', offline / f'{name}.request.der')
            issued = offline / name
            days = '4' if expiring_leaves and name not in expiring_leaves else '1'
            credential('issue', issued, '--ca', ca, '--request', request,
                       '--role', cert_role, '--days', days,
                       *(() if cert_role in ('holder', 'operator') else ('--name', 'learner' if prefix == 'l' else name)))
            shutil.copyfile(issued / 'leaf.der', out / f'{name}.der')
    if stdout_full:
        print('HOST: full stdout reported each published credential bundle; retries left them unchanged', flush=True)
    return hosts


def volume_deployment(cli, out, report, certs, consensus, services, writers, readers=(),
                      operator=False, stdout_full=False):
    report_path = out.with_suffix('.seed.json')
    report_path.write_text(json.dumps(report))
    args = [cli, 'cluster', 'volume-create-deployment', out, '--volume', 'test',
            '--seed-report', report_path, '--ca', certs / 'ca.der']
    if operator:
        args += ['--operator', certs / 'o1.der']
    for i, (peer, service) in enumerate(zip(consensus, services, strict=True), 1):
        args += ['--voter', str(i), peer, f'v{i}', certs / f'v{i}.der',
                 service, f's{i}', certs / f's{i}.der']
    for role, prefix, ids in (('writer', 'w', writers), ('reader', 'r', readers)):
        for i, ident in enumerate(ids, 1):
            args += [f'--{role}', ident, certs / f'{prefix}{i}.der']
    manifest = out / 'deployment.toml'
    if not stdout_full:
        quiet(*args)
        return manifest

    with open('/dev/full', 'wb') as full:
        result = sp.run(args, stdout=full, stderr=sp.PIPE, text=True)
    require(result.returncode == 1 and f'deployment published at {manifest};' in result.stderr and
            'could not deliver deployment path to stdout' in result.stderr and
            'cluster volume-voter --check' in result.stderr and 'panicked' not in result.stderr,
            f'published deployment did not report its receipt failure: {result.returncode} {result.stderr!r}')
    require(manifest.is_file(), 'the reported deployment path does not exist')
    before = {p.name: (p.stat().st_ino, p.read_bytes()) for p in out.iterdir()}
    directory_inode = out.stat().st_ino
    repeat = sp.run(args, capture_output=True, text=True)
    require(repeat.returncode == 1 and f'os error {errno.EEXIST}' in repeat.stderr and not repeat.stdout,
            f'generator did not refuse the existing bundle: {repeat.returncode} {repeat.stderr!r}')
    after = {p.name: (p.stat().st_ino, p.read_bytes()) for p in out.iterdir()}
    require(before == after and out.stat().st_ino == directory_inode,
            'retry changed the published deployment')
    print('HOST: full stdout reported the published deployment; retry left the exact bundle unchanged', flush=True)
    return manifest


def certificate_end(path):
    report = sp.check_output(['openssl', 'x509', '-inform', 'DER', '-in', path,
                              '-noout', '-enddate'], text=True, env={**os.environ, 'LC_ALL': 'C'}).strip()
    name, end = report.split('=', 1)
    require(name == 'notAfter', 'missing certificate expiry')
    return int(datetime.strptime(end, '%b %d %H:%M:%S %Y GMT').replace(tzinfo=timezone.utc).timestamp())


def stage(opts, report, tmp):
    pool, dataset = (report[k] for k in ('pool_id', 'dataset_id'))
    base, certs = tmp / 'base', tmp / 'certs'
    base.mkdir(); certs.mkdir()
    for name in ('bin', 'dev', 'etc', 'proc', 'sys', 'run', 'state'):
        (base / name).mkdir()
    files = [(opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'), (HERE / 'init', 'init')]
    if opts.ublk != 'builtin':
        files.append((opts.ublk, 'ublk.ko'))
    for source, dest in files:
        p = base / dest
        shutil.copyfile(source, p)
        p.chmod(0o755)
    for applet in ('sh', 'mount', 'grep', 'cat', 'ip', 'poweroff', 'sleep', 'insmod', 'mkdir', 'chmod'):
        (base / 'bin' / applet).symlink_to('busybox')
    quiet('cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-pthread', '-static', HERE / 'consumer.c',
          '-o', base / 'bin/consumer')
    paths = runpy.run_path(str(HERE.parent / 'power-cut/run.py'))['elf_runtime_paths']
    def stage_runtime(path):
        p = base / path.relative_to('/')
        p.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, p)
        p.chmod(0o755)

    cli_runtime = paths(opts.cli)
    for lib in cli_runtime:
        stage_runtime(lib)
    if opts.block_replace:
        quiet('cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
              HERE / 'replacement-cut.c', '-ldl', '-o', base / 'replacement-cut.so')
    if opts.seed_install_interrupt or opts.member_rebuild or opts.rebuild_promoted_member or opts.rebuild_after_expiry:
        tool = shutil.which('strace')
        require(tool is not None, 'interrupted seed installation or member rebuild requires strace')
        tracer = Path(tool).resolve()
        shutil.copyfile(tracer, base / 'bin/strace')
        (base / 'bin/strace').chmod(0o755)
        for lib in paths(tracer):
            stage_runtime(lib)
    if opts.reader_host_ram.startswith('fuse-'):
        tool = shutil.which('fusermount3')
        require(tool is not None, 'mixed host RAM requires fusermount3')
        fusermount = Path(tool).resolve()
        shutil.copyfile(fusermount, base / 'bin/fusermount3')
        (base / 'bin/fusermount3').chmod(0o755)
        for lib in paths(fusermount):
            stage_runtime(lib)
        (base / 'fuse-pattern').write_bytes(bytes(range(256)) * 256)
    if opts.rxe_root:
        files = ['bin/rdma', 'bin/ibv_devinfo', 'etc/libibverbs.d', 'lib', 'lib64', 'usr']
        if opts.rxe_driver == 'module':
            files.extend(('ib_core.ko', 'udp_tunnel.ko', 'ip6_udp_tunnel.ko', 'ib_uverbs.ko', 'rdma_rxe.ko'))
        for name in files:
            src, dst = opts.rxe_root / name, base / name
            if src.is_dir():
                shutil.copytree(src, dst, dirs_exist_ok=True)
            else:
                shutil.copyfile(src, dst)
            if dst.is_file() and src.stat().st_mode & 0o111:
                dst.chmod(0o755)
        ip = Path(shutil.which('ip')).resolve()
        (base / 'bin/ip-full').write_bytes(ip.read_bytes())
        (base / 'bin/ip-full').chmod(0o755)
        for lib in paths(ip):
            stage_runtime(lib)
        for lib in cli_runtime:
            prefix = lib.parent.parent
            if lib.name != 'libibverbs.so.1' or prefix.parent != Path('/nix/store'):
                continue
            # The packaged libibverbs loads its own provider by absolute
            # store path; the distro provider in the RXE kit serves its tools.
            providers = list((prefix / 'lib/libibverbs').glob('librxe-rdmav*.so'))
            require(len(providers) == 1, 'expected exactly one packaged RXE provider')
            stage_runtime(providers[0])
            stage_runtime(prefix / 'etc/libibverbs.d/rxe.driver')
    base_gz = tmp / 'base.gz'
    archive(base, base_gz)
    reader_count = 6 if opts.same_dataset_peer_ram else 2
    learner = opts.block_learner or opts.block_replace
    operator = (opts.cancel_writer_ticket or opts.maintenance_hold or opts.operator_expiry or
                opts.credential_preflight or opts.source_pipe_full or learner)
    expiring_leaf = ({'source': 'r1', 'sink': 'r2'}[opts.source_route_expiry] if opts.source_route_expiry else
                     'w2' if opts.cancel_after_expiry else 'w3' if opts.holder_expiry else 'w1' if opts.return_reissue or opts.writer_reboot_reissue else 'r2' if opts.reader_return_reissue else 'r1' if opts.source_return_reissue else 'o1' if opts.operator_expiry else
                     'v3' if opts.consensus_expiry or opts.credential_preflight or opts.live_consensus_expiry else
                     'v1' if opts.live_consensus_leader_expiry else 's3' if opts.service_expiry else
                     's1' if opts.live_service_expiry or opts.client_service_expiry or opts.service_reissue else
                     'l1' if opts.promoted_consensus_reissue else
                     'ls1' if opts.replacement_expiry or opts.promoted_service_reissue else None)
    if opts.member_rebuild and opts.rebuild_after_expiry:
        expiring_leaves = ('v1', 'v2', 'v3', 's1')
    else:
        expiring_leaves = ('v1', 'v2', 'v3') if opts.consensus_reissue else ((expiring_leaf,) if expiring_leaf else ())
    host_credentials = block_credentials(opts.cli, certs, reader_count, operator=operator,
                                         learners=2 if learner else 0, replacement=opts.block_replace,
                                         expiring_leaves=expiring_leaves, source_client_only=opts.source_client_only,
                                         stdout_full=opts.credential_stdout_full)

    if opts.consensus_reissue:
        offline = certs / 'offline'
        other_ca = offline / 'other-ca'
        quiet(opts.cli, 'cluster', 'volume-credentials', 'init-ca', other_ca,
              '--name', 'TideFS isolated block cut', '--days', '7')
        for name, request, role, dns, ca in (
            *((f'current-{slot}', f'v{slot}', 'consensus', f'v{slot}', offline / 'ca') for slot in (1, 2, 3)),
            ('other-key', 'v2', 'consensus', 'v1', offline / 'ca'),
            ('other-name', 'v1', 'consensus', 'v7', offline / 'ca'),
            ('other-role', 'v1', 'service', 'v1', offline / 'ca'),
            ('other-ca', 'v1', 'consensus', 'v1', other_ca),
        ):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / f'consensus-{name}',
                  '--ca', ca, '--request', offline / f'{request}.request.der',
                  '--role', role, '--name', dns, '--days', '4')
            shutil.copyfile(offline / f'consensus-{name}' / 'leaf.der', certs / f'consensus-{name}.der')

    if opts.member_rebuild and opts.rebuild_after_expiry:
        offline = certs / 'offline'
        for name in ('v1', 'v2', 'v3', 's1'):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / f'rebuild-{name}',
                  '--ca', offline / 'ca', '--request', offline / f'{name}.request.der',
                  '--role', 'service' if name == 's1' else 'consensus', '--name', name, '--days', '4')
            shutil.copyfile(offline / f'rebuild-{name}' / 'leaf.der', certs / f'rebuild-{name}.der')

    if opts.service_reissue:
        offline = certs / 'offline'
        other_ca = offline / 'other-ca'
        quiet(opts.cli, 'cluster', 'volume-credentials', 'init-ca', other_ca,
              '--name', 'TideFS isolated block cut', '--days', '7')
        for name, request, role, dns, ca in (
            ('current', 's1', 'service', 's1', offline / 'ca'),
            ('other-key', 's2', 'service', 's1', offline / 'ca'),
            ('other-name', 's1', 'service', 's7', offline / 'ca'),
            ('other-role', 's1', 'consensus', 's1', offline / 'ca'),
            ('other-ca', 's1', 'service', 's1', other_ca),
        ):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / f'service-{name}',
                  '--ca', ca, '--request', offline / f'{request}.request.der',
                  '--role', role, '--name', dns, '--days', '4')

    if opts.promoted_service_reissue or opts.promoted_consensus_reissue:
        offline = certs / 'offline'
        other_ca = offline / 'other-ca'
        quiet(opts.cli, 'cluster', 'volume-credentials', 'init-ca', other_ca,
              '--name', 'TideFS isolated block cut', '--days', '7')
        consensus = opts.promoted_consensus_reissue
        original, role, dns = ('l1', 'consensus', 'learner') if consensus else ('ls1', 'service', 'ls1')
        for name, request, usage, name_on_cert, ca in (
            ('current', original, role, dns, offline / 'ca'),
            ('alternate-original', original, role, dns, offline / 'ca'),
            ('other-key', 'l2' if consensus else 's1', role, dns, offline / 'ca'),
            ('other-name', original, role, 'other-learner' if consensus else 'ls7', offline / 'ca'),
            ('other-role', original, 'service' if consensus else 'consensus', dns, offline / 'ca'),
            ('other-ca', original, role, dns, other_ca),
        ):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / f'promoted-{name}',
                  '--ca', ca, '--request', offline / f'{request}.request.der',
                  '--role', usage, '--name', name_on_cert, '--days', '4')

    if opts.cancel_after_expiry:
        offline = certs / 'offline'
        other_ca = offline / 'ticket-foreign-ca'
        quiet(opts.cli, 'cluster', 'volume-credentials', 'init-ca', other_ca,
              '--name', 'Untrusted test issuer', '--days', '7')
        for name, request, role, ca in (
                ('current', 'w2', 'holder', offline / 'ca'),
                ('wrong-key', 'w3', 'holder', offline / 'ca'),
                ('wrong-role', 'w2', 'operator', offline / 'ca'),
                ('wrong-ca', 'w2', 'holder', other_ca)):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / f'ticket-{name}',
                  '--ca', ca, '--request', offline / f'{request}.request.der',
                  '--role', role, '--days', '4')
            shutil.copyfile(offline / f'ticket-{name}' / 'leaf.der', certs / f'ticket-{name}.der')

    if opts.operator_expiry:
        offline = certs / 'offline'
        for name, request, role in (('operator-current', 'o1', 'operator'),
                                    ('operator-other-key', 'w1', 'operator'),
                                    ('operator-other-role', 'o1', 'holder')):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / name,
                  '--ca', offline / 'ca', '--request', offline / f'{request}.request.der',
                  '--role', role, '--days', '4')
            shutil.copyfile(offline / name / 'leaf.der', certs / f'{name}.der')

    if opts.return_reissue or opts.reader_return_reissue or opts.writer_reboot_reissue:
        offline = certs / 'offline'
        request = 'r2' if opts.reader_return_reissue else 'w1'
        for name, signer, role in (('return-current', request, 'holder'),
                                   ('return-other-key', 'w2', 'holder'),
                                   ('return-other-role', request, 'operator')):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / name,
                  '--ca', offline / 'ca', '--request', offline / f'{signer}.request.der',
                  '--role', role, '--days', '4')
            shutil.copyfile(offline / name / 'leaf.der', certs / f'{name}.der')

    if opts.source_return_reissue:
        offline = certs / 'offline'
        for name, request, role, subject in (
                ('return-current', 'r1', 'frame-source-return', 'r1'),
                ('return-other-key', 'r2', 'frame-source-return', 'r1'),
                ('return-other-role', 'r1', 'frame-source', 'r1'),
                ('return-other-name', 'r1', 'frame-source-return', 'wrong-source')):
            quiet(opts.cli, 'cluster', 'volume-credentials', 'issue', offline / name,
                  '--ca', offline / 'ca', '--request', offline / f'{request}.request.der',
                  '--role', role, '--name', subject, '--days', '4')
            shutil.copyfile(offline / name / 'leaf.der', certs / f'{name}.der')

    def stage_key(name, destination):
        shutil.copyfile(host_credentials / name / 'private.key', destination)
    deployment = volume_deployment(opts.cli, tmp / 'deployment', report, certs,
        [f'192.0.2.{i}:19201' for i in range(1, 4)], [f'192.0.2.{i}:19202' for i in range(1, 4)],
        WRITERS, READERS[:reader_count] if opts.rxe_root else (), operator=operator,
        stdout_full=opts.deployment_stdout_full)
    for slot in range(1, opts.guests + 1):
        role = tmp / f'role-{slot}'
        (role / 'cert').mkdir(parents=True)
        source_ip = SOURCE_TEST_IP if opts.source_connect_cut else f'192.0.2.{SOURCE_SLOT}'
        readers = ''
        if opts.rxe_root:
            target = 7 if opts.replacement_reader else 6
            routes = [(1, '192.0.2.1', 1, 2)] if opts.replacement_reader else [(SOURCE_SLOT, source_ip, 1, 2)]
            if opts.same_dataset_peer_ram:
                routes.extend(((SECOND_SOURCE, f'192.0.2.{SECOND_SOURCE}', 3, 4),
                               (SUCCESSOR_SOURCE, f'192.0.2.{SUCCESSOR_SOURCE}', 5, 6)))
            for src, addr, sender, sink in routes:
                if slot == src:
                    stage_key(f'r{sender}', role / f'cert/r{sender}.key')
                    source = {'source': READERS[sender-1], 'private_key': f'/cert/r{sender}.key',
                              'state_dir': '/state/private/source' if opts.source_state_missing else '/state/private',
                              'sink': READERS[sink-1],
                              'local_gid': gid(slot, opts.rxe_mapped_gid), 'sink_gid': gid(target, opts.rxe_mapped_gid), 'listen': f'{addr}:19203'}
                    (role / 'source.json').write_text(json.dumps(source))
                    readers += f'source_target={target}\n'
                    if opts.source_state_missing:
                        readers += 'source_state_missing=1\n'
                    if opts.source_pipe_full:
                        readers += f'source_holder={source["source"]}\n'
                if slot == target:
                    stage_key(f'r{sink}', role / f'cert/r{sink}.key')
                    reader = {'source': READERS[sender-1], 'source_address': f'{addr}:19203',
                              'source_name': f'r{sender}', 'source_gid': gid(src, opts.rxe_mapped_gid),
                              'local_gid': gid(66 if opts.rxe_mapped_gid == 'missing' else slot, opts.rxe_mapped_gid)}
                    readers += f'reader_{sink}_holder={READERS[sink-1]}\n'
                    if opts.reader_cache_frames is not None:
                        reader['cache_frames'] = opts.reader_cache_frames
                    (role / f'reader-{src}.json').write_text(json.dumps(reader))
        for file in deployment.parent.iterdir():
            shutil.copyfile(file, role / file.name)
        if slot <= 3:
            (role / 'seed-report.json').write_text(json.dumps(report))
            for k, dest in [(f'v{slot}', 'peer.key'), (f's{slot}', 'service.key')]:
                stage_key(k, role / 'cert' / dest)
            if opts.consensus_reissue:
                shutil.copyfile(certs / f'consensus-current-{slot}.der', role / 'cert/consensus-current.der')
                if slot == 1:
                    shutil.copyfile(certs / 'v1.der', role / 'cert/consensus-original.der')
                    for name in ('other-key', 'other-name', 'other-role', 'other-ca'):
                        shutil.copyfile(certs / f'consensus-{name}.der', role / 'cert' / f'consensus-{name}.der')
            if opts.member_rebuild and opts.rebuild_after_expiry:
                shutil.copyfile(certs / f'rebuild-v{slot}.der', role / 'cert/consensus-current.der')
                if slot == 1:
                    shutil.copyfile(certs / 'rebuild-s1.der', role / 'cert/service-current.der')
            if opts.service_reissue and slot == 1:
                for name in ('current', 'other-key', 'other-name', 'other-role', 'other-ca'):
                    shutil.copyfile(certs / 'offline' / f'service-{name}' / 'leaf.der',
                                    role / 'cert' / f'service-{name}.der')
                shutil.copyfile(certs / 's1.der', role / 'cert/service-original.der')
            if opts.roster_drift and slot == 2:
                original = deployment.read_text()
                prefix, *holders = original.split('[[holders]]')
                require(len(holders) == len(WRITERS) and all('role = "writer"' in h for h in holders),
                        'unexpected public deployment holder encoding')
                (role / 'role-drift.toml').write_text(original.replace('role = "writer"', 'role = "reader"', 1))
                head, label, service = prefix.rpartition('[voters.service]')
                require(label and 'incarnation = 1' in service, 'unexpected service encoding')
                # Change the third service's incarnation, leaving local slot keys intact.
                changed = head + label + service.replace('incarnation = 1', 'incarnation = 2', 1)
                (role / 'service-drift.toml').write_text('[[holders]]'.join([changed, *holders]))
                (role / 'reordered.toml').write_text('[[holders]]'.join([prefix, *reversed(holders)]))
        else:
            stage_key(f'w{slot - 3}', role / 'cert/writer.key')
        if opts.cancel_after_expiry and slot == 5:
            for name in ('current', 'wrong-key', 'wrong-role', 'wrong-ca'):
                shutil.copyfile(certs / f'ticket-{name}.der', role / f'cert/ticket-{name}.der')
            shutil.copyfile(certs / 'w2.der', role / 'cert/ticket-expired.der')
        if ((opts.return_reissue or opts.writer_reboot_reissue) and slot == 4) or (opts.reader_return_reissue and slot == 6):
            for name in ('return-current', 'return-other-key', 'return-other-role'):
                shutil.copyfile(certs / f'{name}.der', role / f'cert/{name}.der')
        if opts.source_return_reissue and slot == SOURCE_SLOT:
            for name in ('return-current', 'return-other-key', 'return-other-role', 'return-other-name'):
                shutil.copyfile(certs / f'{name}.der', role / f'cert/{name}.der')
        if operator and (slot == 4 or ((opts.operator_expiry or opts.cancel_writer_ticket) and slot == 6)
                         or (opts.source_pipe_full and slot == SOURCE_SLOT)):
            stage_key('o1', role / 'cert/operator.key')
            if opts.operator_expiry and slot == 6:
                for name in ('operator-current', 'operator-other-key', 'operator-other-role'):
                    shutil.copyfile(certs / f'{name}.der', role / f'cert/{name}.der')
        if learner and slot in (4, 6):
            for i in (1, 2):
                shutil.copyfile(certs / f'l{i}.der', role / 'cert' / f'l{i}.der')
                if slot == 6:
                    stage_key(f'l{i}', role / 'cert' / f'l{i}.key')
            if opts.block_replace:
                shutil.copyfile(certs / 'ls1.der', role / 'cert/ls1.der')
                if slot == 6:
                    stage_key('ls1', role / 'cert/ls1.key')
            if (opts.promoted_service_reissue or opts.promoted_consensus_reissue) and slot == 6:
                for name in ('current', 'alternate-original', 'other-key', 'other-name', 'other-role', 'other-ca'):
                    shutil.copyfile(certs / 'offline' / f'promoted-{name}' / 'leaf.der',
                                    role / 'cert' / f'promoted-{name}.der')
            if slot == 6:
                (role / 'seed-report.json').write_text(json.dumps(report))
        if opts.promoted_consensus_reissue and slot == 1:
            shutil.copyfile(certs / 'l1.der', role / 'cert/promoted-original.der')
            shutil.copyfile(certs / 'offline/promoted-alternate-original/leaf.der', role / 'cert/promoted-alternate-original.der')
        (role / 'role.env').write_text(f'slot={slot}\npool={pool}\ndataset={dataset}\ncount={opts.blocks}\n'
                                      f'writer_holder={WRITERS[slot - 4] if slot > 3 else ""}\n'
                                      f'writer_reboot_recovery={int(opts.writer_reboot_recovery)}\n'
                                      f'writer_reboot_reissue={int(opts.writer_reboot_reissue)}\n'
                                      f'rxe={int(bool(opts.rxe_root))}\n'
                                      f'rxe_driver={opts.rxe_driver}\n'
                                      f'measure_read={int(opts.measure_read and slot == 6)}\n'
                                      f'block_replace={int(opts.block_replace)}\n'
                                      f'saved_successor_route={int(opts.saved_successor_route)}\n'
                                      f'live_block_promotion={int(opts.live_block_promotion)}\n'
                                      f'promoted_reissue_probe={int(opts.promoted_service_reissue or opts.promoted_consensus_reissue)}\n'
                                      f'replacement_expiry={int(opts.replacement_expiry)}\n'
                                      f'live_consensus_expiry={int(opts.live_consensus_expiry)}\n'
                                      f'live_consensus_leader_expiry={int(opts.live_consensus_leader_expiry)}\n'
                                      f'live_service_expiry={int(opts.live_service_expiry)}\n'
                                      f'rebuild_after_expiry={int(opts.rebuild_after_expiry)}\n'
                                      f'rebuild_stdout_full={int(opts.rebuild_stdout_full)}\n'
                                      f'consensus_reissue={int(opts.consensus_reissue or (opts.member_rebuild and opts.rebuild_after_expiry))}\n'
                                      f'service_reissue={int(opts.service_reissue)}\n'
                                      f'client_service_expiry={int(opts.client_service_expiry)}\n'
                                      f'return_renewal={int(opts.return_renewal)}\n'
                                      f'return_stdout_full={int(opts.return_stdout_full)}\n'
                                      f'volume_status_stdout_full={int(opts.volume_status_stdout_full)}\n'
                                      f'cancel_after_expiry={int(opts.cancel_after_expiry)}\n'
                                      f'cancel_ticket_stdout_full={int(opts.cancel_ticket_stdout_full)}\n'
                                      f'planned_recall_stdout_full={int(opts.planned_recall_stdout_full)}\n'
                                      f'retire_stdout_full={int(opts.retire_stdout_full)}\n'
                                      f'maintenance_stdout_full={int(opts.maintenance_stdout_full)}\n'
                                      f'replace_stdout_full={int(opts.replace_stdout_full)}\n'
                                      f'learner_stdout_full={int(opts.learner_stdout_full)}\n'
                                      f'return_reissue={int(opts.return_reissue)}\n'
                                      f'reader_return_reissue={int(opts.reader_return_reissue)}\n'
                                      f'source_return_reissue={int(opts.source_return_reissue)}\n'
                                      f'source_route_expiry={opts.source_route_expiry or ""}\n'
                                      f'second_source={SECOND_SOURCE if opts.same_dataset_peer_ram else 0}\n'
                                      f'successor_source={SUCCESSOR_SOURCE if opts.same_dataset_peer_ram else 0}\n'
                                      f'host_ram={"free" if opts.replacement_reader and slot == 7 else opts.reader_host_ram if slot == 6 else "none"}\n'
                                      f'cache_return_check={int(opts.cache_return_check or opts.idle_reader_return or opts.reader_start_stop or opts.late_reader_host_refusal or opts.same_dataset_peer_ram or opts.replacement_reader or opts.reader_host_ram == "initialize-guard" or opts.reader_host_ram.startswith(("fuse-", "peer-")))}\n'
                                      f'recall_cache={opts.recall_cache or "none"}\n'
                                      f'source_test_ip={SOURCE_TEST_IP if opts.source_connect_cut else ""}\n' + readers)
        with (role / 'role.env').open('a') as role_env:
            if opts.peer_ram_change_count and slot == 6:
                role_env.write('initialize_ram_slots=1\n')
            if opts.zero_blocks:
                role_env.write(f'zero_blocks={opts.zero_blocks}\n')
            if opts.mixed_zero_head or opts.mixed_zero_tail:
                role_env.write(f'mixed_block={"head" if opts.mixed_zero_head else "tail"}\n')
            if opts.pair_refill:
                role_env.write('pair_refill=1\n')
            if opts.peer_resident_bytes:
                role_env.write('long_fragments=1\n')
            if opts.read_window_order and slot == 6:
                order = 'wide split' if opts.read_window_order == 'wide-first' else 'split wide'
                role_env.write(f"read_window_order='{order}'\n")
        overlay = tmp / f'role-{slot}.gz'
        archive(role, overlay)
        with (tmp / f'boot-{slot}.gz').open('xb') as f:
            for p in (base_gz, overlay):
                with p.open('rb') as src:
                    shutil.copyfileobj(src, f)

    if not expiring_leaves:
        return None
    expired = {certs / f'{name}.der' for name in expiring_leaves}
    after = max(certificate_end(path) for path in expired)
    before = min(certificate_end(path) for path in certs.glob('*.der') if path not in expired)
    require(0 < after < before - 1, 'no interval after the target expiry and before the others')
    return after, before


def end(proc, abrupt=False):
    if proc.poll() is None:
        proc.kill()
    status = proc.wait(timeout=10)
    if abrupt:
        require(status == -signal.SIGKILL, 'did not cut the live VM')


def roce_packet(frame):
    if len(frame) >= 62 and frame[12:14] == b'\x86\xdd' and frame[20] == 17:
        udp = 54  # The private RXE link uses no IPv6 extension headers.
    elif len(frame) >= 42 and frame[12:14] == b'\x08\x00' and frame[23] == 17:
        udp = 14 + (frame[14] & 15) * 4
        if udp < 34 or len(frame) < udp + 8 or int.from_bytes(frame[20:22], 'big') & 0x1fff:
            return False
    else:
        return False
    return frame[udp+2:udp+4] == b'\x12\xb7'


def tcp_segment(frame):
    if len(frame) < 54 or frame[12:14] != b'\x08\x00' or frame[23] != 6:
        return None
    ip_len = (frame[14] & 15) * 4
    tcp = 14 + ip_len
    if ip_len < 20 or len(frame) < tcp + 20 or int.from_bytes(frame[20:22], 'big') & 0x3fff:
        return None
    tcp_len = (frame[tcp+12] >> 4) * 4
    end = 14 + int.from_bytes(frame[16:18], 'big')
    if tcp_len < 20 or not tcp + tcp_len <= end <= len(frame):
        return None
    src = int.from_bytes(frame[tcp:tcp+2], 'big')
    dst = int.from_bytes(frame[tcp+2:tcp+4], 'big')
    return src, dst, frame[tcp+13], frame[tcp+tcp_len:end]


def offers_alpn(payload, name):
    # The private guests send a single ClientHello with one ALPN name in
    # one TCP segment. A missed classification fails the fault assertions.
    ext = bytes((0, 16, 0, len(name) + 3, 0, len(name) + 1, len(name)))
    return payload.startswith(b'\x16\x03') and ext + name in payload


class Lab:
    def __init__(self, opts, tmp, stack):
        self.opts, self.tmp, self.stack = opts, tmp, stack
        self.poll = stack.enter_context(selectors.DefaultSelector())
        self.switch_trace = (stack.enter_context(opts.switch_trace.open('x'))
                             if opts.switch_trace else None)
        self.vm, self.wire, self.logs, self.lines, self.partial = {}, {}, {}, {}, {}
        self.mac = {i: bytes((2, 0, 0, 0, 12, i)) for i in range(1, opts.guests + 1)}
        self.traffic, self.roce, self.boot_ids = Counter(), Counter(), set()
        self.cut_rxe = False
        self.cut_reader_control = False
        self.read_probe_leader = None
        self.read_probe_origin = (6, b'tidefs-read/1')
        self.fragment_cut = False
        self.attach_pair_slot = None
        self.cut_attach_pair = False
        self.fragment_before = 0
        self.fragment_demands = set()
        self.frame_connects = 0
        self.source_witness_cut = None
        self.frame_fault = None
        self.cut_source_pair_flows = set()
        self.hold_source_recall = False
        self.held_recall = None
        self.held_recall_demand = None
        self.frame_sessions = set()
        self.frame_selectors = set()
        self.frame_routes = set()
        self.frame_ready = set()
        self.dropped_frame_control = 0
        self.fragment_pairs_dropped = set()
        self.read_probe_flows = {slot: set() for slot in (1, 2, 3)}
        self.read_probe_calls = set()
        self.dropped_probe_replies = Counter()
        self.dropped_rxe = Counter()
        self.dropped_reader_control = Counter()
        self.reader_acquire_flows = {slot: [] for slot in (1, 2, 3)}
        self.reader_acquire_requests = set()
        self.dropped_reader_acquire = Counter()
        self.writer_acquire_voter = None
        self.writer_acquire_flows = []
        self.writer_acquire_fin = False
        self.writer_acquire_reply = None
        self.issue_cut = None
        self.issue_flows = set()
        self.dropped_issues = Counter()
        self.return_flows = set()
        self.return_cut = set()
        self.dropped_returns = Counter()
        self.cut_all_returns = opts.return_recovery
        self.cut_return_requests = opts.return_renewal or opts.return_reissue
        self.cut_return_refresh = False
        self.refresh_flows = set()
        self.dropped_refresh = 0
        self.return_holder_slot = SOURCE_SLOT if opts.source_return_reissue else 6 if opts.reader_return_reissue else 4
        self.write_flows = set()
        self.write_calls = set()
        self.interrupted_write_routes = {}
        self.successor_write_calls = set()
        self.write_cut = None
        self.receipt_flows = set()
        self.receipt_calls = set()
        self.lone_probe = None
        self.lone_acquire_flows = set()
        self.lone_acquire_fin = False
        self.dropped_writes = 0
        self.learner_dials = Counter()
        self.cut_candidate_service = False
        self.dropped_candidate_service = 0
        self.cut_original_service = False
        self.dropped_original_service = Counter()
        self.block_original_campaigns = None
        self.block_promoted_campaigns = False
        self.isolated_voters = set()
        self.split_raft_source = None
        self.renewed_service_only = False
        self.source_raft_drops = 0
        self.cut_warm_witness = False
        self.warm_witness_flow = None
        self.dropped_isolated = Counter()
        self.disks = {p: p.stat().st_ino for p in opts.out.glob('*.raw')}
        self.guest_expiry_window = None

    def spawn(self, slot, mode, source=0, journal='', *, log_label=None):
        require(slot not in self.vm, 'a disk already has a running VM')
        successor_probe = mode == 'after-issue-cut' and self.opts.successor_read_probe_cut
        guest, switch = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
        with guest:
            self.wire[slot] = self.stack.enter_context(switch)
            switch.setblocking(False)
            args = ['qemu-system-x86_64', '-machine', f'q35,accel={self.opts.accel}',
                    '-cpu', 'host' if self.opts.accel == 'kvm' else 'max', '-smp', '2', '-m',
                    '256' if self.opts.writer_reboot_recovery else '1152',
                    '-no-user-config', '-nodefaults', '-display', 'none', '-monitor', 'none',
                    '-serial', 'stdio', '-no-reboot', '-kernel', str(self.opts.kernel),
                    '-initrd', str(self.tmp / f'boot-{slot}.gz'), '-append',
                    f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 net.ifnames=0 tfs_mode={mode} '
                    f'tfs_source={source} tfs_successor_probe={int(successor_probe)} tfs_journal={journal}'
                    + (' tfs_rx_route_cut=1' if self.opts.first_rx_route_cut and mode == 'read-minority' else '')
                    + (' tfs_rxe_route_trace=1' if self.opts.rxe_route_trace and mode in ('source', 'read', 'read-minority') else '')
                    + (' tfs_rxe_mapped_gid=1' if self.opts.rxe_mapped_gid else '')
                    + (' tfs_source_pipe_full=1' if self.opts.source_pipe_full and mode == 'source' else '')
                    + (f' tfs_seed_cut={self.opts.seed_install_interrupt}' if mode in ('seed-interrupt', 'seed-resume') else '')
                    + (f' tfs_test_expiry={self.guest_expiry_window[0]}:{self.guest_expiry_window[1]}'
                       if self.guest_expiry_window is not None else ''),
                    '-netdev', f'socket,id=n,fd={guest.fileno()}',
                    '-device', f'virtio-net-pci,netdev=n,mac={self.mac[slot].hex(":")}' ]
            for i, path in enumerate([self.opts.out / f'state-{slot}.raw'] +
                                     ([self.opts.out / f'pool-{slot}.raw'] if slot <= 3 or ((self.opts.block_learner or self.opts.block_replace) and slot == 6) else [])):
                require(path.stat().st_ino == self.disks[path], 'test disk replaced')
                args += ['-drive', f'if=none,id=d{i},file={path},format=raw,cache=none',
                         '-device', f'virtio-blk-pci,drive=d{i},serial=cut-{i}']
            if mode in ('create', 'seed-interrupt', 'seed-resume', 'rebuild-cut', 'learner-wrong', 'learner-create'):
                args += ['-drive', f'if=none,id=seed,file={self.tmp / "seed.img"},format=raw,readonly=on',
                         '-device', 'virtio-blk-pci,drive=seed,serial=cut-seed']
            serial_input = mode in ('source', 'read-cut', 'read-leader-cut', 'read-minority',
                                    'read-warm-minority', 'read-invalid-ram-pipe', 'read-drain', 'read-issue-cut', 'issue-cut', 'write-minority', 'write-minority-pipe',
                                    'read-fragment-cut', 'write-leader-cut', 'read-source-kill', 'read-connect-cut',
                                    'read-source-return', 'read-start-stop', 'read-late-host-refusal', 'read-reply-cut', 'read-ready-pipe', 'read-fragment-recall', 'read-replacement',
                                    'handoff-fragment', 'read-same-dataset-ram', 'read-held-recall', 'read-source-name',
                                    'write-recall', 'write-recall-pipe', 'write-successor')
            serial_input |= successor_probe or mode in (
                'write-late-host-refusal', 'write-late-pipe',
                'write-return-crash', 'read-return-crash', 'read-source-drain', 'recover-return', 'write-planned-recall', 'write-retire', 'write-maintenance', 'write-learner',
                'write-zeroout', 'operator-reissued-minority', 'operator-reissued-majority',
                'cancel-writer-ticket', 'check-abandoned-ticket', 'recover-rebooted-writer')
            serial_input |= self.opts.live_consensus_expiry and mode in ('create', 'probe', 'write-after-recovery')
            serial_input |= (self.opts.live_service_expiry or self.opts.live_consensus_leader_expiry) and mode in ('create', 'write-after-recovery')
            serial_input |= (self.opts.client_service_expiry or self.opts.saved_successor_route) and mode == 'write-after-recovery'
            serial_input |= (self.opts.promoted_service_reissue or self.opts.promoted_consensus_reissue) and mode == 'probe'
            p = sp.Popen(args, pass_fds=(guest.fileno(),), stdin=sp.PIPE if serial_input else sp.DEVNULL,
                         stdout=sp.PIPE, stderr=sp.STDOUT)
        if p.stdin:
            self.stack.callback(p.stdin.close)
        self.stack.callback(p.stdout.close)
        self.stack.callback(end, p)
        self.vm[slot] = p
        self.logs[slot] = self.stack.enter_context((self.opts.out / f'{slot}-{log_label or mode}.log').open('xb'))
        self.lines[slot], self.partial[slot] = [], b''
        self.poll.register(p.stdout, selectors.EVENT_READ, (slot, 'console'))
        self.poll.register(switch, selectors.EVENT_READ, (slot, 'wire'))

    def take_down(self, slot, cut):
        p = self.vm.pop(slot)
        if cut:
            require(p.poll() is None, f'guest {slot} not live at cut')
            end(p, abrupt=True)
            self.logs[slot].write(b'\nHOST: SIGKILL QEMU\n')
            self.poll.unregister(p.stdout)
        else:
            require(p.wait(timeout=5) == 0, f'holder {slot} did not power off cleanly')
        switch = self.wire.pop(slot)
        self.poll.unregister(switch)
        switch.close()
        self.logs.pop(slot).close()

    def cut_reader_acquire_reply(self, slot, dest, tcp):
        src, dst, flags, payload = tcp
        if slot == 6 and dest <= 3 and dst == 19202 and offers_alpn(payload, b'tidefs-acquire/1'):
            flows = self.reader_acquire_flows[dest]
            if src not in flows:
                flows.append(src)
        if slot == 6 and dest <= 3 and dst == 19202 and flags & 1:
            self.reader_acquire_requests.add((dest, src))
        if dest != 6 or slot > 3 or src != 19202:
            return False
        flows = self.reader_acquire_flows[slot]
        # The first connection discovers the published route. Keep its reply
        # and the second connection's TLS handshake. After the reader sends
        # its authenticated acquisition and FIN, withhold only that reply.
        if len(flows) < 2 or dst != flows[1] or (slot, dst) not in self.reader_acquire_requests:
            return False
        if payload or flags & 5:
            self.dropped_reader_acquire[slot] += 1
            return True
        return False

    def hold_writer_acquire_reply(self, slot, dest, tcp, frame):
        src, dst, flags, payload = tcp
        voter = self.writer_acquire_voter
        if (slot, dest, dst) == (5, voter, 19202):
            if offers_alpn(payload, b'tidefs-acquire/1') and src not in self.writer_acquire_flows:
                self.writer_acquire_flows.append(src)
            if self.writer_acquire_flows[1:2] == [src] and flags & 1:
                # The first stream discovers the route. Let the next complete
                # request through before withholding the granting voter's reply.
                self.writer_acquire_fin = True
        if ((slot, dest, src) == (voter, 5, 19202) and
                self.writer_acquire_flows[1:2] == [dst] and
                self.writer_acquire_fin and (payload or flags & 5)):
            if self.writer_acquire_reply is None and payload:
                self.writer_acquire_reply = (frame, time.monotonic())
            return True
        return False

    def cut_issue_reply(self, slot, dest, tcp):
        src_port, dst_port, flags, payload = tcp
        if slot == 7 and dest <= 3 and dst_port == 19202:
            if self.issue_cut == 'pause':
                return True
            if self.issue_cut == dest and flags & 1:
                # The holder half-closes after its authenticated request. Let
                # that FIN through; drop the response on this stream only.
                self.issue_flows.add((dest, src_port))
        if dest == 7 and slot <= 3 and src_port == 19202 and (slot, dst_port) in self.issue_flows:
            if payload:
                self.dropped_issues[slot, dst_port] += 1
            return bool(payload or flags & 5)
        return False

    def cut_recall_refresh(self, slot, dest, tcp):
        src, dst, flags, payload = tcp
        if slot != self.return_holder_slot or dest > 3 or dst != 19202:
            return False
        flow = dest, src
        if offers_alpn(payload, b'tidefs-self-close/1'):
            self.refresh_flows.add(flow)
        if flow not in self.refresh_flows or not (payload or flags & 1):
            return False
        self.dropped_refresh += 1
        return True

    def cut_return_reply(self, slot, dest, tcp):
        src, dst, flags, payload = tcp
        if slot == self.return_holder_slot and dest <= 3 and dst == 19202:
            if offers_alpn(payload, b'tidefs-return/1'):
                self.return_flows.add((dest, src))
            flow = dest, src
            if self.cut_return_requests and flow in self.return_flows and (payload or flags & 1):
                # Withhold the TLS ClientHello and its retries. No voter
                # can receive a drained return on this connection.
                self.dropped_returns[dest] += 1
                return True
            if flags & 1 and flow in self.return_flows and (self.cut_all_returns or
                    (self.opts.return_cut and len(self.return_cut) < 3)):
                # Drop the reply on the first three return submissions, not
                # the earlier self-close or the subsequent receipt replay.
                self.return_cut.add(flow)
        if dest == self.return_holder_slot and slot <= 3 and src == 19202 and (slot, dst) in self.return_cut:
            if payload:
                self.dropped_returns[slot] += 1
            return bool(payload or flags & 5)
        return False

    def observe_write_call(self, slot, dest, tcp):
        src, dst, flags, payload = tcp
        if slot == 4 and dest <= 3 and dst == 19202:
            flow = dest, src
            if offers_alpn(payload, b'tidefs-write/1'):
                self.write_flows.add(flow)
            if offers_alpn(payload, b'tidefs-write-receipt/1'):
                self.receipt_flows.add(flow)
            if flags & 1 and flow in self.write_flows and flow not in self.write_calls:
                self.write_calls.add(flow)
                if self.opts.write_cut and len(self.write_calls) == 2:
                    # The first block is an acknowledged guard. Deliver the
                    # second request's FIN, but never its authenticated reply.
                    self.write_cut = flow
            if flags & 1 and flow in self.receipt_flows and self.write_cut:
                self.receipt_calls.add(flow)

    def interrupt_write_pass(self, slot, dest, tcp):
        src, dst, _, payload = tcp
        if slot != 4 or dest > 3 or dst != 19202 or not self.write_calls:
            return False
        if (dest not in self.interrupted_write_routes and
                offers_alpn(payload, b'tidefs-write/1')):
            self.interrupted_write_routes[dest] = src
            print(f'HOST: withholding new write handshake to voter {dest} from 4:{src}', flush=True)
        # Withhold the first data call at each voter, not its receipt or
        # recall path. No operand can have reached these TLS sessions.
        return self.interrupted_write_routes.get(dest) == src

    def observe_successor_write(self, slot, dest, tcp):
        src, dst, _, payload = tcp
        successor = 6 if (self.opts.cancel_writer_ticket or self.opts.writer_host_refusal or
                          self.opts.late_writer_host_refusal or self.opts.writer_reboot_recovery or self.opts.source_port_busy) else 5 if (self.opts.writer_handoff or self.opts.return_recovery or self.opts.return_renewal or self.opts.return_reissue or
                          self.opts.planned_recall or self.opts.roster_drift or
                          self.opts.holder_retirement or self.opts.holder_expiry or self.opts.operator_expiry or
                          self.opts.consensus_expiry or self.opts.service_expiry or self.opts.consensus_reissue or self.opts.service_reissue or self.opts.source_route_expiry or
                          self.opts.live_consensus_expiry or self.opts.live_service_expiry or
                          self.opts.live_consensus_leader_expiry or
                          self.opts.client_service_expiry or
                          self.opts.member_rebuild or self.opts.maintenance_hold or self.opts.block_learner or
                          self.opts.block_replace or self.opts.source_client_only) else 8 if self.opts.issue_cut else 7
        if slot == successor and (dest <= 3 or (self.opts.block_replace and dest == 6)) and dst == 19202 and offers_alpn(payload, b'tidefs-write/1'):
            self.successor_write_calls.add((dest, src))

    def cut_write_reply(self, slot, dest, tcp):
        src, dst, flags, payload = tcp
        if dest == 4 and src == 19202 and (slot, dst) == self.write_cut:
            self.dropped_writes += bool(payload)
            return bool(payload or flags & 5)
        return False

    def cut_read_probe(self, slot, dest, segment):
        src, dst, _, payload = segment
        leader = self.read_probe_leader
        holder, alpn = self.read_probe_origin
        if slot == holder and dest <= 3 and dst == 19202 and offers_alpn(payload, alpn):
            self.read_probe_calls.add((dest, src))
        if not (dest == leader and slot <= 3 and src == 19201 and payload and
                any(peer == leader for peer, _ in self.read_probe_calls)):
            return False
        # A failed check drops its interrupted stream. Leave new streams
        # alone after withholding the selected number from each peer.
        flows = self.read_probe_flows[slot]
        if dst not in flows:
            if len(flows) == self.opts.read_probe_streams:
                return False
            flows.add(dst)
            print(f'HOST: withholding voter {slot} response data to {leader}:{dst}', flush=True)
        self.dropped_probe_replies[slot] += 1
        return True

    def cut_frame_control(self, slot, dest, segment):
        src, dst, _, payload = segment
        if slot == 6 and dest == SOURCE_SLOT and dst == 19203:
            if offers_alpn(payload, b'tidefs-rc-frame/1'):
                self.frame_sessions.add(src)
            # Match the encrypted selector (16 bytes), then route (64),
            # whether TCP delivers the two TLS records together or separately.
            if src in self.frame_sessions:
                at = 0
                while at + 5 <= len(payload):
                    tag = payload[at:at+3]
                    size = int.from_bytes(payload[at+3:at+5], 'big')
                    at += 5 + size
                    if at > len(payload):
                        break
                    if tag != b'\x17\x03\x03':
                        continue
                    if size == 33:
                        self.frame_selectors.add(src)
                    elif size == 81 and src in self.frame_selectors:
                        self.frame_routes.add(src)
                    elif size == 49 and src in self.frame_routes:
                        # READY is the transcript digest sent only after the
                        # sink posts its receive. The source must see it to SEND.
                        self.frame_ready.add(src)
            if self.frame_fault == 'ready' and src in self.frame_ready and payload:
                self.dropped_frame_control += 1
                return True
        if (self.frame_fault == 'reply' and slot == SOURCE_SLOT and dest == 6 and src == 19203 and
                dst in self.frame_routes and payload):
            self.dropped_frame_control += 1
            return True
        return False

    def observe_fragment_cut(self, dest, segment):
        src, dst, _, payload = segment
        if dest == SOURCE_SLOT and dst == 19203 and offers_alpn(payload, b'tidefs-rc-frame/1'):
            self.fragment_demands.add(src)
        if not (self.fragment_cut and self.fragment_demands and self.roce[SOURCE_SLOT, 6] > self.fragment_before and
                dest <= 3 and dst == 19202):
            return False
        # Withhold the next sink pair lookup only. Leave source-to-voter
        # checks, recall, and the first fragment's RC traffic connected.
        flow = (dest, src)
        if offers_alpn(payload, b'tidefs-reader-pair/2'):
            self.fragment_pairs_dropped.add(flow)
        return flow in self.fragment_pairs_dropped

    def trace_forward(self, slot, dest, segment, frame, result):
        src, dst, flags, payload = segment
        tcp = 14 + (frame[14] & 15) * 4
        seq = int.from_bytes(frame[tcp+4:tcp+8], 'big')
        ack = int.from_bytes(frame[tcp+8:tcp+12], 'big')
        self.switch_trace.write(f'{time.monotonic_ns()} {slot}:{src} {dest}:{dst} '
                                f'{seq} {ack} {flags:02x} {len(payload)} {result}\n')

    def wait(self, what, done, limit, holders=()):
        deadline = time.monotonic() + limit
        while not done():
            remain = deadline - time.monotonic()
            require(remain > 0, f'timeout: {what}')
            for key, _ in self.poll.select(remain):
                slot, kind = key.data
                if slot not in self.vm:
                    continue  # The console EOF retired this wire in the same poll.
                if kind == 'wire':
                    try:
                        frame = key.fileobj.recv(65535)
                    except BlockingIOError:
                        continue
                    if len(frame) < 14:
                        continue
                    roce, segment = roce_packet(frame), tcp_segment(frame)
                    if ((self.opts.source_return or self.opts.minority_read or self.opts.peer_resident_bytes or
                         self.opts.rxe_mapped_gid == 'missing') and slot == 6 and segment and
                            segment[1] == 19203 and segment[2] & 2):
                        self.frame_connects += 1
                    tcp = segment if segment and 19202 in segment[:2] else None
                    trace = (self.switch_trace and segment and
                             any(port in segment[:2] for port in (19201, 19202, 19203)))
                    for dest, wire in self.wire.items():
                        if dest == slot or not (frame[0] & 1 or frame[:6] == self.mac[dest]):
                            continue
                        if slot in self.isolated_voters or dest in self.isolated_voters:
                            self.dropped_isolated[slot, dest] += 1
                            continue
                        if (self.opts.source_witness_leader_cut and 6 in self.vm and
                                slot == SOURCE_SLOT and dest <= 3 and tcp and
                                tcp[1] == 19202 and offers_alpn(tcp[3], b'tidefs-read/1') and
                                self.source_witness_cut is None):
                            self.source_witness_cut = dest
                            self.trace_forward(slot, dest, segment, frame, 'source-witness-leader-cut')
                            continue
                        if ((self.opts.block_learner or self.opts.block_replace) and dest == 6 and slot <= 3 and
                                segment and segment[1] == 19201 and segment[2] == 2):
                            self.learner_dials[slot] += 1
                        if self.renewed_service_only and segment:
                            # Slot 2 can follow slot 1, but cannot campaign or
                            # serve holders. Only the renewed route is usable.
                            if (slot, dest) == (2, 1) and segment[1] == 19201:
                                continue
                            if (dest == 2 and segment[1] == 19202) or (slot == 2 and segment[0] == 19202):
                                continue
                        # Leave holder RPC and the frame source reachable. Only
                        # voter-to-voter TCP on the Raft port crosses this cut.
                        if (self.split_raft_source in (slot, dest) and slot <= 3 and dest <= 3
                                and segment and 19201 in segment[:2]):
                            self.source_raft_drops += 1
                            if trace:
                                self.trace_forward(slot, dest, segment, frame, 'source-raft-split')
                            continue
                        if (self.cut_original_service and tcp and
                                ((slot in (4, 5) and dest <= 3 and tcp[1] == 19202) or
                                 (dest in (4, 5) and slot <= 3 and tcp[0] == 19202))):
                            self.dropped_original_service[slot, dest] += 1
                            continue
                        # Gate new Raft connections without blocking their replies.
                        if segment and segment[1] == 19201 and ((slot, dest) == (self.block_original_campaigns, 6)
                                or (self.block_promoted_campaigns and (slot, dest) == (6, 1))):
                            continue
                        if self.cut_candidate_service and dest == 6 and slot <= 3 and tcp and tcp[1] == 19202:
                            self.dropped_candidate_service += 1
                            continue
                        if roce and self.cut_rxe and {slot, dest} == {SOURCE_SLOT, 6}:
                            self.dropped_rxe[slot, dest] += 1
                            continue
                        if self.cut_reader_control and tcp and 6 in (slot, dest):
                            self.dropped_reader_control[slot, dest] += 1
                            continue
                        if self.read_probe_leader and segment and self.cut_read_probe(slot, dest, segment):
                            continue
                        if self.cut_warm_witness and slot == 6 and dest == SOURCE_SLOT and tcp and tcp[1] == 19202:
                            src, _, _, payload = tcp
                            if self.warm_witness_flow is None and offers_alpn(payload, b'tidefs-read/1'):
                                self.warm_witness_flow = src
                                self.trace_forward(slot, dest, segment, frame, 'warm-witness-route-cut')
                            if src == self.warm_witness_flow:
                                continue
                        if (((self.opts.attach_leader_cut and self.attach_pair_slot is None) or
                             self.cut_attach_pair) and
                                slot == 6 and dest <= 3 and tcp and tcp[1] == 19202 and
                                offers_alpn(tcp[3], b'tidefs-reader-pair/2')):
                            # attach-reader issues this only after installing its
                            # read grant and before starting the Linux device.
                            self.attach_pair_slot = dest
                            continue
                        if self.hold_source_recall and segment:
                            if (slot == SOURCE_SLOT and tcp and tcp[1] == 19202 and
                                    offers_alpn(tcp[3], b'tidefs-self-close/1')):
                                flow = (dest, tcp[0])
                                if self.held_recall is None:
                                    self.held_recall = (flow, frame, time.monotonic())
                                if flow == self.held_recall[0]:
                                    self.trace_forward(slot, dest, segment, frame, 'held-source-recall')
                                    continue
                            if (slot == 6 and dest == SOURCE_SLOT and segment[1] == 19203 and
                                    offers_alpn(segment[3], b'tidefs-rc-frame/1')):
                                self.held_recall_demand = segment[0]
                        if self.frame_fault and segment and self.cut_frame_control(slot, dest, segment):
                            continue
                        if self.frame_fault == 'pair' and slot == SOURCE_SLOT and dest <= 3 and tcp:
                            src, dst, _, payload = tcp
                            if dst == 19202 and offers_alpn(payload, b'tidefs-reader-pair/2'):
                                self.cut_source_pair_flows.add((dest, src))
                            if (dest, src) in self.cut_source_pair_flows and dst == 19202:
                                if trace:
                                    self.trace_forward(slot, dest, segment, frame, 'source-pair-cut')
                                continue
                        if ((self.opts.reader_cache_frames == 1 or self.opts.fragment_control_cut or self.opts.fragment_recall or
                             self.opts.fragment_leader_cut) and slot == 6 and
                                segment and self.observe_fragment_cut(dest, segment)):
                            continue
                        if tcp and self.opts.reader_acquire_cut and self.cut_reader_acquire_reply(slot, dest, tcp):
                            continue
                        if tcp and self.writer_acquire_voter and self.hold_writer_acquire_reply(slot, dest, tcp, frame):
                            continue
                        if tcp and self.cut_return_refresh and self.cut_recall_refresh(slot, dest, tcp):
                            continue
                        if tcp and ((self.opts.issue_cut and self.cut_issue_reply(slot, dest, tcp)) or
                                    ((self.opts.return_cut or self.cut_all_returns or self.cut_return_requests) and
                                     self.cut_return_reply(slot, dest, tcp))):
                            continue
                        if tcp and self.opts.write_route_cut and self.interrupt_write_pass(slot, dest, tcp):
                            continue
                        if tcp and (self.opts.write_cut or self.opts.write_route_cut):
                            self.observe_write_call(slot, dest, tcp)
                        if tcp and self.opts.write_cut and self.cut_write_reply(slot, dest, tcp):
                            if self.opts.write_leader_cut and tcp[3]:
                                # Drop the reply before killing its sender. A TCP
                                # ACK alone is not evidence that a write committed.
                                self.take_down(slot, cut=True)
                                print(f'HOST: voter {slot} kernel cut before second write reply delivery', flush=True)
                                break  # take_down removed a wire from this iteration.
                            continue
                        if self.opts.rxe_mapped_gid and roce:
                            require(frame[12:14] == b'\x08\x00' and
                                    frame[26:34] == bytes((192, 0, 2, slot, 192, 0, 2, dest)),
                                    'unexpected GIDs on RXE payload wire')
                        try:
                            wire.send(frame)
                        except (BlockingIOError, ConnectionRefusedError) as e:
                            if trace:
                                self.trace_forward(slot, dest, segment, frame, e.errno)
                            continue
                        except OSError as e:
                            # A holder may close its QEMU socket before the
                            # console EOF. EOF still requires a clean exit and
                            # the caller still checks the holder's final marker.
                            if e.errno != errno.ENOTCONN or dest not in holders:
                                raise
                            if trace:
                                self.trace_forward(slot, dest, segment, frame, e.errno)
                            continue
                        if trace:
                            self.trace_forward(slot, dest, segment, frame, 'forwarded')
                        if roce:
                            self.roce[slot, dest] += 1
                        if tcp:
                            self.traffic[slot, dest] += 1
                            if slot == (6 if self.opts.source_route_expiry else 5) and dest == self.lone_probe and tcp[1] == 19202:
                                src, _, flags, payload = tcp
                                if offers_alpn(payload, b'tidefs-acquire/1'):
                                    self.lone_acquire_flows.add(src)
                                if flags & 1 and src in self.lone_acquire_flows:
                                    self.lone_acquire_fin = True
                            if self.opts.minority_write or self.opts.writer_leader_cut:
                                self.observe_write_call(slot, dest, tcp)
                            if (self.opts.writer_host_refusal or self.opts.late_writer_host_refusal or self.opts.cancel_writer_ticket or
                                self.opts.writer_reboot_recovery or
                                self.opts.writer_handoff or self.opts.return_recovery or self.opts.return_renewal or self.opts.return_reissue or
                                self.opts.planned_recall or
                                self.opts.roster_drift or self.opts.holder_retirement or self.opts.holder_expiry or self.opts.operator_expiry or
                                self.opts.consensus_expiry or self.opts.service_expiry or self.opts.consensus_reissue or self.opts.service_reissue or self.opts.source_route_expiry or
                                self.opts.live_consensus_expiry or self.opts.live_service_expiry or
                                self.opts.live_consensus_leader_expiry or self.opts.client_service_expiry or
                                self.opts.member_rebuild or self.opts.source_port_busy or self.opts.source_client_only or
                                self.opts.maintenance_hold or self.opts.block_learner or self.opts.block_replace or
                                self.opts.issue_cut or self.opts.handoff or self.opts.source_return or
                                self.opts.reader_return_reissue or self.opts.source_return_reissue or
                                self.opts.invalid_ram_pipe or self.opts.idle_reader_return or self.opts.reader_start_stop or
                                self.opts.reader_host_refusal or self.opts.late_reader_host_refusal or
                                    self.opts.minority_read or self.opts.source_reply_cut or self.opts.sink_ready_cut or
                                    self.opts.fragment_recall or self.opts.geometry_local):
                                self.observe_successor_write(slot, dest, tcp)
                    continue
                chunk = os.read(key.fd, 65536)
                if not chunk:
                    self.poll.unregister(key.fileobj)
                    require(slot in holders, f'voter {slot} stopped unexpectedly')
                    self.take_down(slot, cut=False)
                    continue
                self.logs[slot].write(chunk)
                self.logs[slot].flush()
                *lines, self.partial[slot] = (self.partial[slot] + chunk).split(b'\n')
                require(len(self.partial[slot]) <= 65536, 'oversized console line')
                for line in lines:
                    msg = line.rstrip(b'\r').decode(errors='replace')
                    self.lines[slot].append(msg)
                    require(not any(m in msg for m in ['CUT-FAIL:', 'Kernel panic', 'BUG:']),
                            f'guest {slot}: {msg}')
                    if m := re.fullmatch(r'CUT-BOOT (\d+) ([0-9a-f-]{36})', msg):
                        require(int(m[1]) == slot and m[2] not in self.boot_ids, 'reused boot identity')
                        self.boot_ids.add(m[2])
                    if msg.startswith(('CUT-', 'cluster voter ', 'cluster frame')):
                        print(f'{slot}: {msg}', flush=True)

    def has(self, slot, text):
        return any(text in line for line in self.lines.get(slot, ()))


def minority_write(lab, votes, leader, elected):
    lab.spawn(4, 'write-minority-pipe' if lab.opts.minority_writer_trace_pipe else 'write-minority')
    lab.wait('exact guard on the live writer', lambda: lab.has(4, 'CUT-MINORITY-WRITE-ARM'), 90)
    require(lab.has(4, 'CUT-EXACT write 1 ') and lab.has(4, 'CUT-EXACT read 1 ') and
            len(lab.write_calls) == 1 and next(iter(lab.write_calls))[0] == elected,
            'no acknowledged guard through the elected voter')
    lab.isolated_voters.update(set(votes) - {elected})
    traffic, writes = lab.traffic.copy(), lab.write_calls.copy()
    refusals = r'cluster writer read: voter quorum; slot (\d+) round (\d+) byte 8392704:'
    replies = r'cluster writer read: holder receive and validate reply; slot (\d+) round (\d+) byte 8392704:'
    if lab.opts.minority_writer_trace_pipe:
        commands = lab.vm[4].stdin
        commands.write(b'WRITE-WITHOUT-QUORUM\n')
        commands.flush()
        lab.wait('minority read refuses with trace pipe full', lambda: lab.has(4, 'CUT-MINORITY-TRACE-FULL') or
                 lab.has(4, 'CUT-MINORITY-TRACE-BLOCKED'), 30, holders=(4,))
        quorum = {m.groups() for line in lab.lines[elected] if (m := re.search(refusals, line))}
        require(any(int(slot) == elected for slot, _ in quorum) and lab.write_calls == writes and
                all(lab.dropped_isolated[elected, other] for other in lab.isolated_voters),
                'no isolated voter read refusal or an unexpected write during minority')
        if lab.has(4, 'CUT-MINORITY-TRACE-BLOCKED'):
            commands.close()
            lab.wait('negative control read released by draining stderr', lambda: 4 not in lab.vm, 30, holders=(4,))
            holder = {m.groups() for line in lab.lines[4] if (m := re.search(replies, line))}
            require(lab.has(4, 'CUT-MINORITY-TRACE-RELEASED') and quorum & holder,
                    'the blocked read was not isolated to its trace')
            raise RuntimeError('full writer trace pipe blocked the Linux read refusal')
        lab.isolated_voters.clear()
        with commands:
            commands.write(b'CHECK-RESTORED-WRITER\n')
        lab.wait('same writer recovered and returned', lambda: 4 not in lab.vm, 90, holders=(4,))
        grants = reissue_grants(lab, 4, 'CUT-MINORITY-TRACE-GRANTS')
        require(len(grants) == 1 and grants[0]['holder'] == WRITERS[0] and grants[0]['mode'] == 'write' and
                reissue_grants(lab, 4, 'CUT-MINORITY-TRACE-RETURNED') == [] and
                lab.has(4, 'CUT-EXACT direct-one 1') and
                not any(re.search(replies, line) for line in lab.lines[4]),
                'the full pipe changed the writer grant, data or return')
        print('PASS: full writer trace pipe did not delay exact minority EIO; same writer recovered and returned',
              flush=True)
        return
    with lab.vm[4].stdin as commands:
        commands.write(b'WRITE-WITHOUT-QUORUM\n')
    lab.wait('minority write and local teardown', lambda: 4 not in lab.vm, 75, holders=(4,))
    attempted = lab.write_calls - writes
    require(lab.has(4, 'CUT-MINORITY-WRITER-READ-EIO'), 'missing direct writer read refusal')
    quorum = {m.groups() for line in lab.lines[elected] if (m := re.search(refusals, line))}
    holder = {m.groups() for line in lab.lines[4] if (m := re.search(replies, line))}
    require(any(int(slot) == elected for slot, _ in quorum & holder),
            'missing correlated voter quorum and holder reply refusals')
    require(lab.has(4, 'CUT-MINORITY-WRITE-EIO AND RETIRED'),
            'missing direct DATA refusal or local teardown')
    require(all(lab.dropped_isolated[elected, other] for other in lab.isolated_voters) and
            lab.traffic[elected, 4] > traffic[elected, 4] and
            {slot for slot, _ in attempted} == {elected},
            'no write call through the one reachable voter during the cut')
    print(f'Voter {elected} remained reachable; blocked frames: {dict(lab.dropped_isolated)}', flush=True)
    for slot in votes:
        lab.take_down(slot, cut=True)
        lab.lines[slot] = []
    lab.isolated_voters.clear()
    for slot in votes:
        lab.spawn(slot, 'reopen')
    lab.wait('fresh majority after minority write', lambda: leader() and
             all(lab.has(s, 'holder service on') for s in votes), 120)
    lab.spawn(5, 'probe-busy')
    lab.wait('distinct writer refused by majority', lambda: 5 not in lab.vm, 90, holders=(5,))
    require(lab.has(5, 'CUT-WRITER-BUSY') and len(lab.boot_ids) == lab.opts.guests + 3,
            'reopened majority did not retain the old writer grant')
    prefix = 'tidefsctl block attach-writer:'
    errors = [line for line in lab.lines[4] if line.startswith(prefix)]
    require(any('final writable backend flush did not complete' in line and
                'unsettled or failed block write' in line for line in errors),
            f'writer terminal error lost the final flush cause: {errors}')
    if lab.opts.volume_status_stdout_full:
        grants = reissue_grants(lab, 4, 'CUT-STATUS-CURRENT')
        require(len(grants) == 1 and grants[0]['holder'] == WRITERS[0] and grants[0]['mode'] == 'write',
                'no confirmed live writer before checking stdout')
        unknown, = [json.loads(line.removeprefix('CUT-STATUS-MINORITY ')) for line in lab.lines[4]
                    if line.startswith('CUT-STATUS-MINORITY ')]
        require(unknown['status'] == 'unknown' and 'grants' not in unknown,
                'no majority was reported as an empty grant set')
        require(all(lab.has(4, f'CUT-STATUS-STDOUT-{variant} 1')
                    for variant in ('CONFIRMED-JSON', 'CONFIRMED-TEXT', 'UNKNOWN-JSON')) and
                lab.has(4, 'could not deliver quorum-confirmed reservation view to stdout:') and
                lab.has(4, 'no quorum-confirmed reservation view; could not deliver unknown status to stdout:'),
                'reservation status failed without a controlled, outcome-specific stdout error')
    print('PASS: direct minority write refused; restarted majority retained the old grant', flush=True)


def writer_machine_cut(lab, votes, leader, expiry_window):
    def grant(slot):
        status, = [json.loads(line) for line in lab.lines[slot] if line.startswith('{')]
        require(status['status'] == 'confirmed' and status['source'] == 'quorum' and
                status['voter_slot'] in votes and status['applied_index'] > 0,
                'no authoritative grant observation')
        row, = status['grants']
        require(row['holder'] == WRITERS[0] and row['mode'] == 'write' and
                row['incarnation'] > 0 and row['serial'] > 0 and not row['recall_requested'],
                f'wrong live writer grant: {row}')
        return status

    def probe(slot, baseline):
        traffic = lab.traffic.copy()
        lab.spawn(slot, 'probe-busy')
        lab.wait('committed busy refusal to another enrolled writer', lambda: slot not in lab.vm,
                 90, holders=(slot,))
        require(lab.has(slot, 'CUT-WRITER-BUSY') and
                any(lab.traffic[s, slot] > traffic[s, slot] for s in votes),
                'no busy refusal through a reachable voter')
        view = grant(slot)
        require(all(view[k] == baseline[k] for k in ('pool_id', 'dataset_id', 'grants')) and
                view['applied_index'] >= baseline['applied_index'],
                'writer machine loss or probe changed the reserved authority')
        return view

    lab.spawn(4, 'write-machine-cut')
    lab.wait('flushed writer guard and live direct opener', lambda: lab.has(4, 'CUT-WRITER-MACHINE-ARM'), 90)
    require(lab.has(4, f'CUT-EXACT write {lab.opts.blocks} ') and
            lab.has(4, f'CUT-EXACT direct-sweep {lab.opts.blocks}'),
            'missing exact flushed guard through Linux ublk')
    original = grant(4)
    lab.take_down(4, cut=True)
    print('HOST: SIGKILL QEMU writer while the grant and Linux opener were held', flush=True)
    before_restart = probe(5, original)
    if lab.opts.writer_reboot_recovery:
        writer_reboot_recovery(lab, votes, leader, original, expiry_window)
        return
    for slot in votes:
        lab.take_down(slot, cut=True)
    for slot in votes:
        lab.spawn(slot, 'reopen')
    lab.wait('fresh majority on the unchanged voter disks', lambda: leader() and
             all(lab.has(s, 'holder service on') for s in votes), 120)
    # The first attempt consumed its local single-use writer state.
    after_restart = probe(6, before_restart)
    require(len(lab.boot_ids) == 9, 'missing a distinct boot for each cut/reopen boundary')
    old = original['grants'][0]
    print(f"PASS: holder {old['holder']} incarnation {old['incarnation']} grant {old['serial']} "
          f"retained across writer and voter cuts (index {original['applied_index']} -> "
          f"{before_restart['applied_index']} -> {after_restart['applied_index']}); no successor device",
          flush=True)


def writer_reboot_recovery(lab, votes, leader, original, expiry_window):
    require(lab.has(4, 'CUT-REBOOTED-WRITER-SAME-BOOT-REFUSED'), 'missing same-kernel negative')
    serial = original['grants'][0]['serial']
    for slot in votes:
        lab.take_down(slot, cut=True)
    if lab.opts.writer_reboot_reissue:
        require(expiry_window is not None, 'missing isolated holder expiry window')
        lab.guest_expiry_window = expiry_window
    lab.spawn(votes[0], 'reopen')
    lab.wait('single original voter reopens', lambda: lab.has(votes[0], 'holder service on'), 90)
    lab.spawn(4, 'recover-rebooted-writer', journal=str(serial))
    lab.wait('new writer boot cannot return to a minority',
             lambda: lab.has(4, 'CUT-REBOOTED-WRITER-MINORITY-REFUSED'), 60, holders=(4,))
    for slot in votes[1:]:
        lab.spawn(slot, 'reopen')
    lab.wait('existing voters reelect from unchanged disks', lambda: leader() and
             all(lab.has(slot, 'holder service on') for slot in votes), 120, holders=(4,))
    if lab.opts.writer_reboot_reissue:
        require(all(lab.has(slot, 'CUT-EXPIRY-CLOCK ') for slot in (*votes, 4)),
                'voters and recovering holder did not pass the expiry window')
    lab.vm[4].stdin.write(b'RECOVER-WRITER\n')
    lab.vm[4].stdin.flush()
    lab.wait('rebooted original writer confirms the saved return twice', lambda: 4 not in lab.vm, 90, holders=(4,))
    indices = [m.group(1) for line in lab.lines[4]
               if (m := re.match(rf'return confirmed: .* grant {serial} committed at index (\d+)', line))]
    missed, = [m.group(1) for line in lab.lines[4]
               if (m := re.search(rf'grant {serial} committed at index (\d+).*could not deliver', line))]
    require(lab.has(4, 'CUT-REBOOTED-WRITER-ORDINARY-REFUSED') and
            lab.has(4, 'CUT-REBOOTED-WRITER-RETURNED') and indices == [missed] * (3 if lab.opts.writer_reboot_reissue else 2),
            'missing exact repeated return receipt')
    if lab.opts.writer_reboot_reissue:
        require(lab.has(4, 'CUT-REBOOTED-WRITER-EXPIRED-LEAF-REFUSED'),
                'missing expired leaf and reissue identity refusals')
    lab.spawn(6, 'write-after-recovery')
    lab.wait('distinct writer reads the old bytes and syncs new bytes', lambda: 6 not in lab.vm, 90, holders=(6,))
    check_successor(lab, 6, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 10, 'missing a distinct boot across holder and voter cuts')
    print(f'PASS: rebooted original Linux writer returned grant {serial} at index {indices[0]}; exact successor', flush=True)


def check_successor(lab, slot, mode, blocks):
    require(len(lab.successor_write_calls) == 1,
            f'successor {slot} started {len(lab.successor_write_calls)} write RPCs, expected one')
    milestones = iter((f'CUT-EXACT read {blocks} ',
                       f'CUT-EXACT write-one {blocks + 1}',
                       f'CUT-EXACT read {blocks + 1} ',
                       f'CUT-HOLDER-DONE {mode}'))
    next_marker = next(milestones)
    for line in lab.lines.get(slot, ()):
        if line.startswith(next_marker) and (next_marker.endswith(' ') or line == next_marker):
            next_marker = next(milestones, None)
            if next_marker is None:
                return
    raise RuntimeError(f'successor {slot} missing ordered milestone {next_marker!r}')


def writer_host_refusal(lab, leader):
    lab.spawn(4, 'write')
    lab.wait('original writer synced and returned', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, 'CUT-EXACT read 2 ') and lab.has(4, 'CUT-HOLDER-DONE write'), 'no original data')
    def report_for(marker):
        prefix = marker + ' '
        report, = [json.loads(line[len(prefix):]) for line in lab.lines[5] if line.startswith(prefix)]
        require(report['status'] == 'confirmed' and report['source'] == 'quorum' and
                report['own_pending_writer_ticket'] is None, f'{marker}: {report}')
        return report

    if lab.opts.late_writer_host_refusal:
        lab.writer_acquire_voter = leader()
        lab.spawn(5, 'write-late-pipe' if lab.opts.late_writer_pipe_full else 'write-late-host-refusal')
        lab.wait('withheld writer acquisition reply', lambda: lab.writer_acquire_reply is not None, 60, holders=(5,))
        commands = lab.vm[5].stdin
        commands.write(b'MASK-CONTROL\n')
        commands.flush()
        lab.wait('masked control after confirmed acquisition', lambda: lab.has(5, 'CUT-WRITER-CONTROL-MASKED'),
                 2, holders=(5,))
        before = report_for('CUT-WRITER-LATE-BEFORE')
        grant, = before['grants']
        require(grant['holder'] == WRITERS[1] and grant['mode'] == 'write' and
                grant['serial'] > 0 and not grant['recall_requested'], f'wrong held grant: {grant}')
        frame, held_at = lab.writer_acquire_reply
        require(time.monotonic() - held_at < 2, 'mask did not complete inside the acquisition deadline')
        lab.writer_acquire_voter = None
        lab.wire[5].send(frame)
        lab.wait('late host refusal and exact grant return', lambda: 5 not in lab.vm, 60, holders=(5,))
        require(not lab.has(5, 'CUT-WRITER-LATE-PIPE-BLOCKED'),
                'a full stderr pipe retained the unused writer grant')
        require(lab.has(5, 'CUT-WRITER-LATE-HOST-REFUSED'), 'missing late host refusal')
        after = report_for('CUT-WRITER-LATE-AFTER')
        require(not after['grants'] and after['applied_index'] > before['applied_index'] and
                (lab.opts.late_writer_pipe_full or lab.has(5, 'writer grant returned at committed index')),
                f'unused grant was not returned: {after}')
    else:
        lab.spawn(5, 'write-host-refusal')
        lab.wait('writer preflight refusal with quorum up', lambda: 5 not in lab.vm, 90, holders=(5,))
        require(lab.has(5, 'CUT-WRITER-HOST-REFUSED'), 'missing writer preflight refusal')
        for phase in ('BEFORE', 'immediate', 'handoff'):
            report = report_for(f'CUT-WRITER-HOST-{phase}')
            require(not report['grants'], f'{phase} left a grant: {report}')
    lab.spawn(6, 'write-after-recovery')
    lab.wait('distinct writer reads, syncs and returns', lambda: 6 not in lab.vm, 120, holders=(6,))
    check_successor(lab, 6, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 6, 'missing a separate kernel for each voter and writer')
    outcome = ('writer returned its unused committed grant after late refusal' if lab.opts.late_writer_host_refusal
               else 'incompatible writer spent no activation, grant or ticket')
    print(f'PASS: {outcome}; distinct writer verified exact blocks', flush=True)


def linux_zeroout(lab, votes, leader):
    lab.spawn(4, 'write-zeroout')
    lab.wait('Linux discard refusal and exact acknowledged zeroout',
             lambda: lab.has(4, 'CUT-LINUX-NATIVE-ZEROOUT-COMPLETE'), 120, holders=(4,))
    require(lab.has(4, 'CUT-LINUX-DISCARD-REFUSED-UNCHANGED') and
            lab.has(4, 'CUT-LINUX-ZEROOUT-ACKED-EXACT') and 4 in lab.vm,
            'missing Linux discard refusal, exact zeroout or still-attached writer')
    for slot in votes:
        lab.take_down(slot, cut=True)
    for slot in votes:
        lab.spawn(slot, 'reopen')
    lab.wait('fresh majority on the unchanged voter disks', lambda: leader() and
             all(lab.has(s, 'holder service on') for s in votes), 120)
    commands = lab.vm[4].stdin
    commands.write(b'RETURN-ZEROOUT-WRITER\n')
    commands.flush()
    lab.wait('original writer verified cold data and returned', lambda: 4 not in lab.vm,
             120, holders=(4,))
    require(lab.has(4, 'CUT-LINUX-ZEROOUT-COLD-EXACT') and
            lab.has(4, 'CUT-HOLDER-DONE write-zeroout'), 'missing cold readback and committed original return')
    lab.spawn(5, 'read-zeroout')
    lab.wait('exact cold zeroout and successor return', lambda: 5 not in lab.vm,
             120, holders=(5,))
    require(lab.has(5, 'CUT-LINUX-ZEROOUT-COLD-EXACT') and
            lab.has(5, 'CUT-HOLDER-DONE read-zeroout'), 'missing cold Linux readback or successor return')
    print('PASS: clustered Linux discard refused unchanged; zeroout and both guards survived voter loss', flush=True)


def writer_handoff(lab, elected):
    planned = lab.opts.planned_recall
    mode = ('write-planned-recall' if planned else
            'write-recall-pipe' if lab.opts.live_writer_pipe_full else 'write-recall')
    lab.spawn(4, mode)
    lab.wait('exact old writer guard and retained Linux opener',
             lambda: lab.has(4, 'CUT-OLD-WRITER-PINNED'), 90)
    if planned:
        lab.isolated_voters.update({1, 2, 3} - {elected})
        serial = lab.vm[4].stdin
        serial.write(b'RECALL-MINORITY\n')
        serial.flush()
        lab.wait('planned recall refused in minority',
                 lambda: lab.has(4, 'CUT-RECALL-MINORITY-UNKNOWN'), 30)
        require(all(lab.dropped_isolated[elected, other] for other in lab.isolated_voters),
                'no voter traffic withheld during minority recall')
        lab.isolated_voters.clear()
        serial.write(b'RECALL-MAJORITY\n')
        serial.flush()
        lab.wait('operator recall confirmed before a successor starts',
                 lambda: lab.has(4, 'CUT-PLANNED-RECALL-CONFIRMED') and
                 lab.has(4, 'CUT-OLD-WRITER-RECALLED'), 80)
    lab.spawn(5, 'write-successor')
    lab.wait('old writer observed quorum recall and successor is ready to check',
             lambda: lab.has(4, 'CUT-OLD-WRITER-RECALLED') and lab.has(5, 'CUT-SUCCESSOR-ARM'), 30)
    with lab.vm[5].stdin as commands:
        commands.write(b'CHECK-WRITER-WAITING\n')
    lab.wait('successor has a queue ticket but no device', lambda: lab.has(5, 'CUT-SUCCESSOR-WAITING'), 12)
    require(not lab.successor_write_calls and not lab.has(4, 'CUT-OLD-WRITER-RETURNED'),
            'a writer advanced before the old opener was released')
    with lab.vm[4].stdin as commands:
        commands.write(b'CLOSE-OPENER\n')
    lab.wait('old writer retires or demonstrably blocks on stderr', lambda: 4 not in lab.vm, 50, holders=(4,))
    if lab.opts.live_writer_pipe_full:
        def view(marker):
            prefix = marker + ' '
            report, = [json.loads(line[len(prefix):]) for line in lab.lines[4] if line.startswith(prefix)]
            require(report['status'] == 'confirmed' and report['source'] == 'quorum', f'{marker}: {report}')
            return report
        recall = view('CUT-LIVE-PIPE-RECALL')
        grant, = recall['grants']
        require(grant['mode'] == 'write' and grant['holder'] == WRITERS[0] and
                grant['serial'] > 0 and grant['recall_requested'], f'wrong recalled grant: {grant}')
        after = view('CUT-LIVE-PIPE-AFTER')
        if lab.has(4, 'CUT-LIVE-PIPE-BLOCKED'):
            require(grant in after['grants'], f'pipe blocked only after the grant cleared: {after}')
            require(False, 'a full stderr pipe retained the recalled live writer grant')
        require(after['applied_index'] > recall['applied_index'] and
                all(g['holder'] != grant['holder'] for g in after['grants']),
                f'old grant did not return after retirement: {after}')
    lab.wait('successor retires after exact I/O', lambda: 5 not in lab.vm, 120, holders=(5,))
    require(lab.has(4, 'CUT-OLD-WRITER-RETURNED'), 'old writer did not retire and commit return')
    check_successor(lab, 5, 'write-successor', lab.opts.blocks)
    if lab.opts.planned_recall_stdout_full:
        grants = reissue_grants(lab, 4, 'CUT-RECALL-STDOUT-STATUS')
        require(len(grants) == 1 and grants[0]['holder'] == WRITERS[0] and
                grants[0]['serial'] == 1 and grants[0]['mode'] == 'write' and grants[0]['recall_requested'],
                'recall output failure did not leave the original grant marked and charged')
        require(lab.has(4, 'CUT-RECALL-STDOUT-EXIT 1') and any(
            re.search(r'grant 1 marked at index [1-9][0-9]* \(voter \d+\); return and fencing not confirmed', line)
            and 'could not deliver recall receipt to stdout:' in line for line in lab.lines[4]),
            'committed recall did not report its receipt-delivery failure')
    print('PASS: successor waited for live writer retirement and committed return before exact I/O', flush=True)


def cancel_writer_ticket(lab, votes, elected, expiry_window):
    owner, waiter, successor = 4, 5, 6

    def send(slot, command):
        serial = lab.vm[slot].stdin
        serial.write(f'{command}\n'.encode())
        serial.flush()

    lab.spawn(owner, 'write-recall')
    lab.wait('old writer holds an exact device opener',
             lambda: lab.has(owner, 'CUT-OLD-WRITER-PINNED'), 90)
    lab.spawn(waiter, 'write-successor')
    lab.wait('waiter started and owner recalled',
             lambda: lab.has(waiter, 'CUT-SUCCESSOR-ARM') and
             lab.has(owner, 'CUT-OLD-WRITER-RECALLED'), 30)
    send(waiter, 'CHECK-WRITER-WAITING')
    lab.wait('exact ticket before waiter cut', lambda: lab.has(waiter, 'CUT-SUCCESSOR-WAITING'), 12)
    tickets = [m[1] for line in lab.lines[waiter]
               if (m := re.fullmatch(r'CUT-SUCCESSOR-WAITING ([1-9][0-9]*)', line))]
    require(len(tickets) == 1, 'no exact writer ticket')
    ticket = tickets[0]
    # Keep the pre-cut number only as the host oracle. Recovery must not
    # receive it, and the waiter's original log lives in the cut kernel.
    lab.take_down(waiter, cut=True)
    send(owner, 'CLOSE-OPENER')
    lab.wait('old device retires and old grant returns independently', lambda: owner not in lab.vm,
             40, holders=(owner,))
    require(lab.has(owner, 'CUT-OLD-WRITER-RETURNED'), 'old writer did not return')

    lab.spawn(successor, 'check-abandoned-ticket')
    lab.wait('no grant remains but ticket still prevents maintenance',
             lambda: lab.has(successor, 'CUT-ABANDONED-TICKET-BLOCKS'), 30)
    send(successor, f'FOREIGN {ticket}')
    lab.wait('other writer and wrong key cannot cancel this ticket',
             lambda: successor not in lab.vm, 30, holders=(successor,))
    require(lab.has(successor, 'CUT-FOREIGN-TICKET-REFUSED'), 'foreign ticket refusal missing')

    if lab.opts.cancel_after_expiry:
        # Every service must verify the live leaf under the post-expiry clock.
        for slot in votes:
            lab.take_down(slot, cut=True)
        lab.guest_expiry_window = expiry_window
        for slot in votes:
            lab.spawn(slot, 'reopen')
        lab.wait('all three original journals reopen after writer expiry',
                 lambda: all(lab.has(s, 'holder service on') and lab.has(s, 'CUT-EXPIRY-CLOCK') for s in votes) and
                 any(lab.has(s, 'confirmed a fresh majority') for s in votes), 90)
        elected = next(s for s in votes if lab.has(s, 'confirmed a fresh majority'))

    # Keep one service reachable but withhold all its other voting peers.
    lab.isolated_voters.update(set(votes) - {elected})
    lab.spawn(waiter, 'cancel-writer-ticket')
    lab.wait('same stopped incarnation is available for recovery, without admission',
             lambda: lab.has(waiter, 'CUT-TICKET-RECOVERY-ARM'), 30)
    if lab.opts.cancel_after_expiry:
        require(lab.has(waiter, 'CUT-EXPIRED-TICKET-ORIGINAL-REFUSED'),
                'no expired original refusal')
    send(waiter, 'MINORITY')
    lab.wait('minority cannot report its pending ticket', lambda: lab.has(waiter, 'CUT-TICKET-MINORITY'), 35)
    require(all(lab.dropped_isolated[elected, peer] for peer in lab.isolated_voters),
            'no consensus traffic withheld from lone voter')
    lab.isolated_voters.clear()
    send(waiter, 'MAJORITY')
    lab.wait('exact ticket discovered without the old log',
             lambda: lab.has(waiter, f'CUT-DISCOVERED-WRITER-TICKET {ticket}'), 30)
    if lab.opts.cancel_after_expiry:
        require(lab.has(waiter, 'CUT-EXPIRED-TICKET-WRONG-IDENTITIES-REFUSED'),
                'recovery credentials were not tested before inspecting the ticket')
    observed = [line for line in lab.lines[waiter] if line.startswith('{') and
                '"own_pending_writer_ticket":' in line]
    require(len(observed) == 1, 'no confirmed own-ticket view')
    responding = json.loads(observed[0])['voter_slot']
    lab.isolated_voters.update(set(votes) - {responding})
    send(waiter, 'CANCEL-MINORITY')
    lab.wait('minority cannot confirm cancellation of the discovered ticket',
             lambda: lab.has(waiter, 'CUT-TICKET-CANCEL-MINORITY'), 35)
    lab.isolated_voters.clear()
    send(waiter, 'CANCEL-MAJORITY')
    lab.wait('exact paused ticket and its repeat confirm with quorum', lambda: waiter not in lab.vm,
             40, holders=(waiter,))
    require(lab.has(waiter, 'CUT-TICKET-CANCELLED-AND-REPLAYED'), 'no confirmed cancellation')
    require(not lab.successor_write_calls, 'device issued writes before cancellation')

    lab.spawn(successor, 'write-after-recovery', log_label='different-writer-after-cancel')
    lab.wait('distinct writer verifies, writes, reads back and returns', lambda: successor not in lab.vm,
             90, holders=(successor,))
    check_successor(lab, successor, 'write-after-recovery', lab.opts.blocks)
    require(lab.has(successor, 'writer grant returned at committed index'), 'successor did not return')
    if lab.opts.cancel_ticket_stdout_full:
        prefix = 'CUT-TICKET-STDOUT-STATUS '
        status, = [json.loads(line.removeprefix(prefix)) for line in lab.lines[waiter] if line.startswith(prefix)]
        require(status['status'] == 'confirmed' and status['source'] == 'quorum' and
                status['own_pending_writer_ticket'] is None and status['grants'] == [],
                'first cancellation did not commit before stdout failed')
        require(lab.has(waiter, 'CUT-TICKET-STDOUT-EXIT 1') and any(
            f'writer ticket {ticket} cancellation confirmed:' in line and
            'could not deliver cancellation receipt to stdout:' in line for line in lab.lines[waiter]),
            'committed ticket cancellation did not report its receipt-delivery failure')
    print(f'PASS: exact ticket {ticket} discovered from quorum without the old log; live data and returns preserved', flush=True)


def holder_retirement(lab, votes, elected):
    lab.spawn(4, 'write-retire')
    lab.wait('exact original writes and clean return', lambda: lab.has(4, 'CUT-RETIRE-RETURNED'), 120, holders=(4,))
    require(lab.has(4, 'CUT-EXACT read 2 '), 'no exact original data')

    def command(action):
        serial = lab.vm[4].stdin
        serial.write((action + '\n').encode())
        serial.flush()

    lab.isolated_voters.update(set(votes) - {elected})
    command('RETIRE-MINORITY')
    lab.wait('minority cannot confirm retirement',
             lambda: lab.has(4, 'CUT-RETIRE-MINORITY-UNKNOWN'), 30, holders=(4,))
    require(all(lab.dropped_isolated[elected, other] for other in lab.isolated_voters),
            'no voter traffic withheld during minority retirement')
    lab.isolated_voters.clear()
    command('RETIRE-MAJORITY')
    lab.wait('retirement confirmed', lambda: lab.has(4, 'CUT-RETIRE-CONFIRMED'), 80, holders=(4,))
    for slot in votes:
        lab.take_down(slot, cut=True)
    for slot in votes:
        lab.spawn(slot, 'reopen')
    lab.wait('fresh majority after voter restart', lambda: all(lab.has(s, 'holder service on') for s in votes) and
             any(lab.has(s, 'confirmed a fresh majority') for s in votes), 90)
    command('RETIRE-RETRY')
    lab.wait('original holder cannot acquire from a new local state path',
             lambda: 4 not in lab.vm, 90, holders=(4,))
    require(lab.has(4, 'CUT-RETIRE-REPLAYED'), 'missing exact retirement receipt or acquisition refusal')
    lab.spawn(5, 'write-after-recovery')
    lab.wait('other writer reads the old bytes, writes and returns', lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 8, 'missing independent kernel restart')
    if lab.opts.retire_stdout_full:
        prefix = f'retirement confirmed: holder {WRITERS[0]} incarnation 1 retired at index '
        receipts = [line.split(' (voter ', 1)[0] for line in lab.lines[4] if line.startswith(prefix)]
        require(len(receipts) == 2 and receipts[0] == receipts[1] and receipts[0][len(prefix):].isdigit(),
                'no stable retirement receipt through the voter restart')
        require(lab.has(4, 'CUT-RETIRE-STDOUT-EXIT 1') and any(
            f'{receipts[0]} (voter ' in line and 'could not deliver retirement receipt to stdout:' in line
            for line in lab.lines[4]), 'committed retirement did not report its exact receipt-delivery failure')
    print('PASS: retired exact holder remained denied across voter restart; other holder recovered exact blocks', flush=True)


def block_learner(lab, votes, elected, expiry_window):
    lab.spawn(4, 'write-learner')
    lab.wait('initial writer wrote and returned', lambda: lab.has(4, 'CUT-LEARNER-WRITTEN'),
             120, holders=(4,))
    require(lab.has(4, 'CUT-EXACT read 2 '), 'no exact initial blocks')
    lab.spawn(6, 'learner-wrong')
    lab.wait('different same-CA learner listening', lambda: lab.has(6, 'listening on'), 90)
    candidate_state = lab.opts.out / 'state-6.raw'

    def command(action, marker, seconds=100):
        lab.vm[4].stdin.write((action + '\n').encode())
        lab.vm[4].stdin.flush()
        lab.wait(action, lambda: lab.has(4, marker), seconds, holders=(4,))

    lab.isolated_voters.update(set(votes) - {elected})
    command('LEARNER-MINORITY-ADMIT', 'CUT-LEARNER-MINORITY-ADMIT')
    require(all(lab.dropped_isolated[elected, other] for other in lab.isolated_voters),
            'no original voting traffic withheld during learner admission')
    require(not lab.learner_dials, 'Raft dialed the candidate before applying its admission')
    lab.isolated_voters.clear()
    command('LEARNER-ADMIT', 'CUT-LEARNER-ADMITTED ')
    require(lab.learner_dials, 'no connection attempted to the same-name different leaf')
    lab.take_down(6, cut=True)
    # The different valid leaf served from a throwaway journal and a
    # separately enrolled seed. Preserve both images for inspection.
    pool = lab.opts.out / 'pool-6.raw'
    for path in (candidate_state, pool):
        path.rename(path.with_suffix('.wrong.raw'))
    with candidate_state.open('xb') as f:
        f.truncate(384 << 20)
    quiet('mkfs.ext4', '-q', '-F', candidate_state)
    with pool.open('xb') as f:
        f.truncate(lab.opts.member_mib << 20)
    for path in (candidate_state, pool):
        lab.disks[path] = path.stat().st_ino
    lab.spawn(6, 'learner-create')
    lab.wait('exact learner listening on its new member', lambda: lab.has(6, 'listening on'), 90)
    command('LEARNER-READY', 'CUT-LEARNER-READY ')
    leader = next(s for s in votes if lab.has(s, 'confirmed a fresh majority'))
    lab.isolated_voters.update(set(votes) - {leader})
    before = lab.dropped_isolated.copy()
    command('LEARNER-MINORITY-READY', 'CUT-LEARNER-MINORITY-READY')
    require(any(lab.dropped_isolated[leader, other] > before[leader, other]
                for other in lab.isolated_voters), 'no original voter traffic was withheld')
    lab.isolated_voters.clear()

    for slot in (*votes, 6):
        lab.take_down(slot, cut=True)
    if lab.opts.consensus_reissue:
        lab.guest_expiry_window = expiry_window
    for slot in votes:
        lab.spawn(slot, 'reopen')
    lab.spawn(6, 'learner-reopen')
    lab.wait('majority and learner reopened on original journals',
             lambda: lab.has(6, 'listening on') and all(lab.has(s, 'holder service on') for s in votes) and
             any(lab.has(s, 'confirmed a fresh majority') for s in votes), 90)
    if lab.opts.consensus_reissue:
        require(all(lab.has(s, 'CUT-CONSENSUS-REISSUE-ACTIVE') for s in votes),
                'replacement probe can use an original voter without the active reissue')
    if lab.opts.block_replace:
        lab.cut_candidate_service = True
        command('REPLACEMENT-SERVICE-CUT', 'CUT-REPLACEMENT-SERVICE-REFUSED')
        require(lab.dropped_candidate_service > 0, 'did not withhold the candidate service proof')
        lab.cut_candidate_service = False
        def parked():
            return [s for s in votes if lab.has(s, 'CUT-PARK-BEFORE-FINAL')]

        for attempt in range(1, 4):
            # A request can commit the joint entry and lose its reply before
            # proposing final. Replay only the frozen operands in guest 4.
            unconfirmed = f'CUT-REPLACEMENT-UNCONFIRMED {attempt}'
            lab.vm[4].stdin.write(b'LEARNER-REPLACE\n')
            lab.vm[4].stdin.flush()
            lab.wait('final WAL append parked or exact replacement reply unconfirmed',
                     lambda: parked() or lab.has(4, unconfirmed), 90, holders=(4,))
            cut = parked()
            if cut:
                break
        require(cut, 'no voter parked before final WAL append after exact replacement replay')
        print(f'HOST: SIGKILL all participant kernels before final append on {cut}', flush=True)
        for slot in (*votes, 6):
            lab.take_down(slot, cut=True)
        lab.wait('interrupted replacement did not confirm',
                 lambda: lab.has(4, unconfirmed), 40, holders=(4,))
        for slot in votes:
            if not (lab.opts.promoted_consensus_reissue and slot == 1):
                lab.spawn(slot, 'reopen-joint')
        if lab.opts.promoted_service_reissue:
            lab.spawn(6, 'learner-probe-reissue-before-final')
            lab.wait('a renewed service refused before the final replacement', lambda: 6 not in lab.vm,
                     90, holders=(4, 6))
            require(lab.has(6, 'CUT-PROMOTED-REISSUE-BEFORE-FINAL-REFUSED'),
                    'candidate accepted reissue before replacement')
        if lab.opts.promoted_consensus_reissue:
            for slot, mode, marker in ((6, 'learner-consensus-before-final', 'CUT-PROMOTED-CONSENSUS-PREMATURE'),
                                       (1, 'reopen-promoted-original-before-final', 'CUT-PROMOTED-ORIGINAL-REFUSED')):
                # Neither local journal has applied the final entry yet.
                lab.spawn(slot, mode)
                lab.wait(f'{mode} while joint', lambda: slot not in lab.vm, 90, holders=(4, slot))
                require(lab.has(slot, marker), f'{mode} did not refuse before final')
                if slot == 1:
                    lab.spawn(slot, 'reopen-joint')
        lab.spawn(6, 'learner-joint')
        lab.wait('reopened original and candidate journals after the joint cut',
                 lambda: all(lab.has(s, 'holder service on') for s in (*votes, 6)), 90)
        lab.isolated_voters.update({2, 6})
        command('REPLACEMENT-JOINT-OLD-ONLY', 'CUT-REPLACEMENT-JOINT-OLD-ONLY-UNCONFIRMED')
        lab.isolated_voters.clear()
        lagging = 6 if lab.opts.lagging_replacement else 1 if lab.opts.lagging_original else None
        if lagging is not None:
            # The other three can finish replacement without this slot.
            print(f'HOST: keep guest {lagging} isolated through the final replacement receipt', flush=True)
            lab.isolated_voters.add(lagging)
            dropped_at_cut = sum(count for pair, count in lab.dropped_isolated.items() if lagging in pair)
        command('REPLACEMENT-CHECK-JOINT', 'CUT-REPLACEMENT-JOINT-HELD')
        if lab.opts.live_block_promotion:
            # Slots 1, 2 and 4 satisfy both joint majorities without the
            # retiring slot. The leader we cut must be a successor voter.
            lab.isolated_voters.add(3)
        command('REPLACEMENT-RETRY', 'CUT-REPLACEMENT-COMMITTED')
        if lagging is not None:
            require(sum(count for pair, count in lab.dropped_isolated.items() if lagging in pair) > dropped_at_cut,
                    'the final replacement did not withhold traffic to the lagging voter')
        if lab.opts.live_block_promotion:
            candidate = lab.vm[6]
            command('REPLACEMENT-CHECK-LIVE', 'CUT-REPLACEMENT-LIVE-LEADER ')
            leader, = [int(m[1]) for line in lab.lines[4]
                       if (m := re.fullmatch(r'CUT-REPLACEMENT-LIVE-LEADER ([12])', line))]
            survivor = 3 - leader
            # Only the surviving original and promoted voter can now form a
            # quorum. Block the survivor's outbound Raft connections to slot 4
            # so only the continuously running promoted voter can lead.
            print(f'HOST: cut old leader {leader}; keep live slot 4 and original slot {survivor}', flush=True)
            lab.block_original_campaigns = survivor
            lab.take_down(leader, cut=True)
            lab.wait('same promoted process confirms a fresh majority',
                     lambda: lab.has(6, 'confirmed a fresh majority'), 30, holders=(4,))
            command('REPLACEMENT-RESUME-LIVE', 'CUT-REPLACEMENT-RESUMED')
            lab.wait('operator node stopped', lambda: 4 not in lab.vm, 30, holders=(4,))
            lab.spawn(5, 'write-after-recovery')
            lab.wait('exact I/O through the live promoted voter', lambda: 5 not in lab.vm, 150, holders=(5,))
            check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
            require(lab.vm[6] is candidate and candidate.poll() is None and
                    {dst for dst, _ in lab.successor_write_calls} == {6},
                    'the original learner did not stay alive and serve the successor write')
            print('PASS: slot 4 led and served exact ublk I/O and grant return without restarting after final promotion', flush=True)
            return
        if lab.opts.saved_successor_route:
            command('REPLACEMENT-SAVE-ROUTE', 'CUT-SAVED-SUCCESSOR ')
            saved, = [line.split()[1] for line in lab.lines[4] if line.startswith('CUT-SAVED-SUCCESSOR ')]
            require(re.fullmatch(r'[A-Za-z0-9+/=]{1,8192}', saved), 'invalid public route transfer')
        # Never let the original three form a successor majority without
        # both survivors. Slot 3 is the retired original voter.
        for slot in (*votes, 6):
            lab.take_down(slot, cut=True)
        lab.isolated_voters.update({2, 6})
        for slot in votes:
            lab.spawn(slot, 'reopen-minority')
        lab.spawn(6, 'learner-final')
        lab.wait('replacement and two original slots on the network',
                 lambda: all(lab.has(s, 'holder service on') for s in (*votes, 6)), 90)
        before = lab.dropped_isolated.copy()
        command('REPLACEMENT-OLD-MAJORITY', 'CUT-REPLACEMENT-OLD-MAJORITY-REFUSED')
        require(any(lab.dropped_isolated[p] > before[p] for p in ((1, 2), (1, 6), (2, 1), (6, 1))),
                'no cross-partition traffic withheld during the stale quorum probe')
        lab.isolated_voters.clear()
        if lab.opts.replacement_expiry:
            for slot in (*votes, 6):
                lab.take_down(slot, cut=True)
                lab.lines[slot] = []
            lab.guest_expiry_window = expiry_window
            for slot in votes[:2]:
                lab.spawn(slot, 'reopen', log_label='reopen-after-replacement-expiry')
            lab.wait('two incumbent journals recovered the successor quorum',
                     lambda: any(lab.has(s, 'confirmed a fresh majority') for s in votes[:2]), 90, holders=(4,))
            lab.spawn(6, 'probe-expired-replacement-service')
            lab.wait('expired replacement holder-service rejected', lambda: 6 not in lab.vm, 90, holders=(6,))
            require(lab.has(6, 'CUT-EXPIRED-REPLACEMENT-SERVICE-REFUSED'), 'expired endpoint did not refuse startup')
            after, before = expiry_window
            command(f'REPLACEMENT-EXPIRED {after}:{before}', 'CUT-REPLACEMENT-EXPIRED-RECEIPT')
            command('REPLACEMENT-RESUME', 'CUT-REPLACEMENT-RESUMED')
            lab.wait('operator node stopped', lambda: 4 not in lab.vm, 30, holders=(4,))
            lab.spawn(5, 'write-after-recovery')
            lab.wait('exact I/O through both surviving voters', lambda: 5 not in lab.vm, 150, holders=(5,))
            check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
            print('PASS: after replacement service expiry, the exact receipt and hold survived and the successor majority served exact I/O', flush=True)
            return
        lab.isolated_voters.update({2, 3})
        if lab.opts.check_promoted_service or lab.opts.check_promoted_consensus:
            lab.take_down(6, cut=True)
            modes = (('learner-no-service', 'learner-wrong-service') if lab.opts.check_promoted_service
                     else ('learner-wrong-consensus-route',))
            for mode in modes:
                lab.spawn(6, mode)
                lab.wait(f'promoted voter refuses {mode}', lambda: 6 not in lab.vm, 30, holders=(4, 6))
                require(lab.has(6, f'CUT-PROMOTED-REOPEN-REFUSED {mode}'), 'missing exact promoted startup refusal')
            lab.spawn(6, 'learner-final', log_label='learner-final-exact-identities')
            lab.wait('promoted voter restarts with its recorded identities',
                     lambda: lab.has(6, 'holder service on'), 90, holders=(4,))
        if lab.opts.saved_successor_route:
            if lab.opts.promoted_service_reissue or lab.opts.promoted_consensus_reissue:
                journal, = [line for line in lab.lines[6] if 'journal ID ' in line]
                for slot in (*votes, 6):
                    lab.take_down(slot, cut=True)
                lab.isolated_voters.clear()
                lab.guest_expiry_window = expiry_window
                if lab.opts.rebuild_after_expiry:
                    replace_member_disk(lab, 6, journal.rsplit(' ', 1)[1])
                consensus = lab.opts.promoted_consensus_reissue
                mode = 'learner-promoted-consensus-reissue' if consensus else 'learner-promoted-service-reissue'
                lab.spawn(6, mode)
                lab.wait('promoted listener with renewed certificate and original journal',
                         lambda: lab.has(6, 'holder service on'), 90, holders=(4,))
                marker = 'CUT-PROMOTED-CONSENSUS-REISSUE-ACTIVE' if consensus else 'CUT-PROMOTED-SERVICE-REISSUE-ACTIVE'
                require(journal in lab.lines[6] and lab.has(6, marker),
                        'promoted listener changed journal or skipped the active credential')

                def require_no_authority(label):
                    lab.spawn(5, 'probe', log_label=label)
                    lab.wait('probe awaits its saved route', lambda: lab.has(5, 'CUT-NEED-SUCCESSOR-ROUTE'),
                             40, holders=(4, 5))
                    lab.vm[5].stdin.write((saved + '\n').encode())
                    lab.vm[5].stdin.flush()
                    lab.wait('cannot grant a writer or confirm status', lambda: 5 not in lab.vm,
                             90, holders=(4, 5))
                    require(lab.has(5, 'CUT-LONE-REFUSED'), 'probe found unexpected authority')

                require_no_authority('probe-renewed-lone')
                lab.cut_original_service = True
                survivor_journal = None
                if consensus:
                    lab.spawn(1, 'reopen-minority', log_label='reopen-promoted-survivor-without-original')
                    lab.wait('survivor without the promoted DER is listening',
                             lambda: lab.has(1, 'holder service on'), 90, holders=(4,))
                    survivor_journal, = [line for line in lab.lines[1] if 'journal ID ' in line]
                    require_no_authority('probe-renewed-without-original')
                    require(not any(lab.has(s, 'confirmed a fresh majority') for s in (1, 6)),
                            'an original without the original slot 4 DER counted its renewal')
                    lab.take_down(1, cut=True)
                    lab.spawn(1, 'reopen-promoted-original-wrong')
                    lab.wait('wrong old DER refused against final original journal',
                             lambda: 1 not in lab.vm, 90, holders=(4, 1))
                    require(lab.has(1, 'CUT-PROMOTED-ORIGINAL-REFUSED'), 'peer accepted another old DER')
                    if not lab.opts.rebuild_after_expiry:
                        # A blocked dial does not stop the local Raft term from
                        # increasing. Stop slot 4 so slot 1 can advance its term
                        # before we let the renewed slot 4 rejoin as a follower.
                        lab.take_down(6, cut=True)
                        lab.block_promoted_campaigns = True
                        lab.spawn(1, 'reopen-promoted-original', log_label='reopen-promoted-survivor-as-leader')
                        lab.wait('original starts without the promoted peer',
                                 lambda: lab.has(1, 'holder service on'), 60, holders=(4,))
                        # No wire to slot 4 exists yet. Pump the switch while
                        # slot 1 advances past several election timeouts.
                        advance = time.monotonic() + 8
                        lab.wait('give the original several election timeouts',
                                 lambda: time.monotonic() >= advance, 15, holders=(4,))
                        lab.spawn(6, mode, log_label='learner-promoted-consensus-follower')
                        lab.wait('original leader authenticates the renewed slot 4 TLS server',
                                 lambda: lab.has(1, 'confirmed a fresh majority'), 60, holders=(4,))
                        require(survivor_journal in lab.lines[1] and journal in lab.lines[6],
                                'the original leader or its promoted follower changed journal')
                        lab.take_down(1, cut=True)
                        lab.block_promoted_campaigns = False
                lab.block_original_campaigns = 1
                lab.spawn(1, 'reopen-promoted-original' if consensus else 'reopen-minority', log_label='reopen-promoted-survivor')
            else:
                # Wait until final has reached the pair before forcing which of
                # them leads. Only the promoted service should be reachable.
                lab.wait('the surviving pair first confirms a quorum',
                         lambda: any(lab.has(s, 'confirmed a fresh majority') for s in (1, 6)),
                         60, holders=(4,))
                if not lab.has(6, 'confirmed a fresh majority'):
                    lab.take_down(1, cut=True)
                    lab.block_original_campaigns = 1
                    lab.spawn(1, 'reopen-minority', log_label='reopen-saved-follower')
                lab.cut_original_service = True
            lab.wait('promoted voter leads the surviving pair',
                     lambda: lab.has(6, 'confirmed a fresh majority'), 60, holders=(4,))
            command('REPLACEMENT-ONLY-SAVED-ROUTE', 'CUT-REPLACEMENT-RESUMED')
            lab.spawn(5, 'write-after-recovery')
            lab.wait('fresh writer awaits saved public route', lambda: lab.has(5, 'CUT-NEED-SUCCESSOR-ROUTE'), 40, holders=(4, 5))
            lab.vm[5].stdin.write((saved + '\n').encode())
            lab.vm[5].stdin.flush()
            lab.wait('exact I/O through the saved route', lambda: 5 not in lab.vm, 150, holders=(4, 5))
            check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
            require({dst for dst, _ in lab.successor_write_calls} == {6}, 'writer escaped the only reachable service')
            require(lab.dropped_original_service[4, 1] > 0 and lab.dropped_original_service[5, 1] > 0,
                    'the reachable original voter service was not actually withheld')
            lab.isolated_voters.add(1)
            command('REPLACEMENT-SAVED-MINORITY', 'CUT-SAVED-SUCCESSOR-MINORITY-REFUSED')
            lab.wait('operator node stopped', lambda: 4 not in lab.vm, 30, holders=(4,))
            if lab.opts.promoted_consensus_reissue:
                require(set(lab.vm) == {1, 6} and len(lab.boot_ids) == 29,
                        'unexpected membership or missing promoted consensus renewal boot')
                if lab.opts.rebuild_after_expiry:
                    print('PASS: rebuilt slot 4 led after renewal; no original DER or no quorum refused', flush=True)
                else:
                    print('PASS: renewed promoted consensus authenticated in both directions; no DER or no quorum refused', flush=True)
            elif lab.opts.promoted_service_reissue:
                require(set(lab.vm) == {1, 6} and len(lab.boot_ids) == 23,
                        'unexpected membership or missing promoted renewal boot')
                print('PASS: renewed promoted service through the same published route and original journal', flush=True)
            else:
                require(len(lab.boot_ids) in (19, 20), 'missing independent replacement kernel restart')
            require(lab.has(4, 'CUT-SAVED-ROUTE-EXACT-RETRY') and
                    'CUT-SAVED-ROUTE-STDOUT-EXIT 1' in lab.lines[4] and any(
                        'saved successor route /state/private/deployment/deployment.toml.successor; live quorum still required' in line and
                        'could not deliver saved route receipt to stdout:' in line for line in lab.lines[4]),
                    'saved successor route did not report its receipt-delivery failure')
            print('PASS: saved slot 4 route enabled fresh quorum status, exact resume, ublk writes and return; no quorum still refused', flush=True)
            return
        # Heal the surviving pair. In the lagging-original case, allow
        # slot 1 to answer but require the promoted voter to initiate Raft.
        if lab.opts.lagging_original:
            lab.block_original_campaigns = 1
        expected_leaders = (6,) if lab.opts.lagging_original else (1, 6)
        lab.wait('the only successor majority elects a leader',
                 lambda: any(lab.has(s, 'confirmed a fresh majority') for s in expected_leaders),
                 60, holders=(4,))
        if lab.opts.rebuild_promoted_member:
            journal, = [m[1] for l in lab.lines[6]
                        if (m := re.fullmatch(r'cluster learner 4: journal ID ([0-9a-f]{64})', l))]
            lab.take_down(6, cut=True)
            replace_member_disk(lab, 6, journal)
            lab.spawn(6, 'learner-rebuilt')
            lab.wait('rebuilt voter started with the original journal',
                     lambda: lab.has(6, 'holder service on'), 90, holders=(4,))
            require(lab.has(6, f'journal ID {journal}'), 'rebuild changed the promoted journal identity')
        command('REPLACEMENT-RESUME', 'CUT-REPLACEMENT-RESUMED')
        lab.wait('operator node stopped', lambda: 4 not in lab.vm, 30, holders=(4,))
        lab.spawn(5, 'write-after-recovery')
        lab.wait('only the successor majority can complete exact I/O', lambda: 5 not in lab.vm, 150, holders=(5,))
        check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
        served_by = {dest for dest, _ in lab.successor_write_calls}
        require(served_by <= set(expected_leaders), f'write escaped the expected successor routes: {served_by}')
        require(len(lab.boot_ids) == 19 + 3 * int(lab.opts.rebuild_promoted_member or lab.opts.check_promoted_service)
                + 2 * int(lab.opts.check_promoted_consensus),
                'missing independent replacement kernel restart')
        if lab.opts.rebuild_promoted_member:
            print('PASS: after the interrupted member rebuild, exact I/O required the promoted voter with its original journal', flush=True)
        if lab.opts.replace_stdout_full:
            lines = lab.lines[4]
            intent, hold = next(line.split()[1:] for line in lines if line.startswith('CUT-REPLACEMENT-STDOUT-STATUS '))
            require(lab.has(4, 'CUT-REPLACEMENT-STDOUT-EXIT 1') and any(
                f'voter replacement committed: retired=3 incoming=4 intent={intent} ' in line and
                f'check live maintenance status before resuming hold={hold}' in line and
                'could not deliver voter replacement receipt to stdout:' in line for line in lines),
                'committed voter replacement did not report its exact receipt-delivery failure')
        print(f'PASS: stale old majority refused after full restart; the only successor majority served exact writes via guest {next(iter(served_by))}', flush=True)
        if lab.opts.replacement_reader:
            replacement_reader(lab)
        return
    command('LEARNER-RECOVER', 'CUT-LEARNER-RECOVERED')
    lab.wait('operator node stopped', lambda: 4 not in lab.vm, 30, holders=(4,))
    require(not lab.has(6, 'holder service on') and not lab.has(6, 'confirmed a fresh majority'),
            'learner offered voting or holder service')
    lab.spawn(5, 'write-after-recovery')
    lab.wait('successor reads original blocks and commits one more', lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 11, 'missing independent learner or voter kernel restart')
    if lab.opts.learner_stdout_full:
        lines = lab.lines[4]
        admission, = [line.split()[-1] for line in lines if line.startswith('CUT-LEARNER-ADMITTED ')]
        hold, root = next(line.split()[1:] for line in lines if line.startswith('CUT-LEARNER-READY '))
        require(lab.has(4, 'CUT-LEARNER-STDOUT-ADMIT 1') and any(
            f'learner admitted: slot=4 admission={admission} ' in line and
            'not a vote or readiness confirmation' in line and 'could not deliver learner admission to stdout:' in line
            for line in lines), 'committed learner admission did not report its exact receipt-delivery failure')
        require(lab.has(4, 'CUT-LEARNER-STDOUT-READY 1') and any(
            f'learner ready: slot=4 hold={hold} admission={admission} ' in line and f'root={root} ' in line and
            'observation only' in line and 'could not deliver learner readiness to stdout:' in line
            for line in lines), 'learner readiness did not report the exact held root when stdout failed')
    print('PASS: exact nonvoting learner survived restart; wrong leaf and minority refused; successor recovered exact blocks', flush=True)


def read_during_source_recall(lab, source):
    lab.wait('cold reader mounted before its single demand',
             lambda: lab.has(6, 'CUT-HELD-RECALL-ARM'), 60)
    before = lab.roce.copy()
    lab.hold_source_recall = True
    lab.wait('source recall TLS hello held', lambda: lab.held_recall is not None, 10)
    (voter, port), frame, start = lab.held_recall
    print(f'HOST: holding source recall to voter {voter} on TCP port {port}', flush=True)
    commands = lab.vm[6].stdin
    commands.write(b'READ-HELD-RECALL\n')
    commands.flush()
    lab.wait('reader opened an authenticated frame protocol',
             lambda: lab.held_recall_demand is not None, 1.5)
    exact = lambda: lab.has(6, 'CUT-HELD-RECALL-EXACT')
    if lab.opts.hold_source_recall == 'serial':
        # Observe the outstanding socket while withholding just the recall.
        lab.wait('serial source isolated from demand while poll is held',
                 lambda: time.monotonic() >= start + 0.9, 1.6)
        require(not exact() and lab.roce == before, 'serial source served during its held recall')
    else:
        lab.wait('exact cold read while the source recall is still held', exact, 1.8)
        require(lab.roce[source, 6] > before[source, 6] and lab.roce[6, source] > before[6, source],
                'held-recall read did not use cross-kernel RXE')
    elapsed = time.monotonic() - start
    require(elapsed < 2.8, 'recall may already have expired before release')
    print(f'HOST: releasing source recall after {elapsed:.3f}s; exact before release={exact()}', flush=True)
    lab.hold_source_recall = False
    lab.wire[voter].send(frame)
    lab.trace_forward(source, voter, tcp_segment(frame), frame, 'released-source-recall')
    lab.wait('single exact Linux read', exact, 20)
    forward, reverse = (lab.roce[source, 6] - before[source, 6], lab.roce[6, source] - before[6, source])
    require(forward and reverse, 'no exact data via RXE')
    with commands:
        commands.write(b'STOP-READER\n')
    lab.wait('sink committed return', lambda: 6 not in lab.vm, 90, holders=(6,))
    require(lab.has(6, 'CUT-HELD-RECALL-RETURNED'), 'no exact sink return')
    with lab.vm[source].stdin as commands:
        commands.write(b'STOP-SOURCE\n')
    lab.wait('source committed return', lambda: source not in lab.vm, 90, holders=(source,))
    require(lab.has(source, 'CUT-SOURCE-DONE') and
            lab.has(source, 'cluster frame source: grant returned at committed index'), 'no exact source return')
    print(f'PASS: {lab.opts.hold_source_recall} held recall; exact Linux read, RXE {forward}/{reverse}, both grants returned',
          flush=True)


def replacement_reader(lab):
    # The promoted voter must participate in each fresh quorum. Start the
    # only frame source on the surviving original member, not the learner.
    for slot in (1, 2, 3):
        lab.take_down(slot, cut=True)
    lab.isolated_voters.clear()
    lab.spawn(1, 'source', log_label='replacement-source')
    lab.wait('source grant in successor majority', lambda: lab.has(1, 'cluster frame source: grant '), 90)
    lab.spawn(7, 'read-replacement', 1)
    lab.wait('exact cold ublk read with promoted voter', lambda: lab.has(7, 'CUT-REPLACEMENT-COLD'), 90)
    require(lab.roce[1, 7] and lab.roce[7, 1] and lab.traffic[6, 7],
            'missing cross-kernel RXE or promoted voter traffic')
    before, traffic = lab.roce.copy(), lab.traffic.copy()
    with lab.vm[7].stdin as commands:
        commands.write(b'READ-WARM\n')
    lab.wait('exact warm ublk read and draining grant', lambda: 7 not in lab.vm, 90, holders=(7,))
    require(lab.has(7, 'CUT-REPLACEMENT-WARM') and lab.roce == before and
            any(lab.traffic[s, 7] > traffic[s, 7] for s in (1, 6)),
            'warm read fetched payload or never contacted the successor quorum')
    require(lab.has(7, 'CUT-READER-CACHE-DRAINED') and lab.has(7, 'CUT-REPLACEMENT-RETURNED'),
            'no exact reader return')
    with lab.vm[1].stdin as commands:
        commands.write(b'STOP-SOURCE\n')
    lab.wait('source committed return', lambda: 1 not in lab.vm, 90, holders=(1,))
    require(lab.has(1, 'CUT-SOURCE-DONE') and lab.has(1, 'cluster frame source: grant returned at committed index'),
            'no exact source return')
    print('PASS: the successor majority served cold and retained Linux ublk reads', flush=True)


def maintenance_hold(lab, votes, elected):
    lab.spawn(4, 'write-maintenance')
    lab.wait('live writer refused maintenance, then returned', lambda: lab.has(4, 'CUT-MAINTENANCE-RETURNED'),
             120, holders=(4,))
    require(lab.has(4, 'CUT-EXACT read 2 '), 'no exact original data')

    def command(action):
        serial = lab.vm[4].stdin
        serial.write((action + '\n').encode())
        serial.flush()

    lab.isolated_voters.update(set(votes) - {elected})
    command('MAINTENANCE-MINORITY')
    lab.wait('minority cannot inspect or enter maintenance',
             lambda: lab.has(4, 'CUT-MAINTENANCE-MINORITY'), 55, holders=(4,))
    require(all(lab.dropped_isolated[elected, other] for other in lab.isolated_voters),
            'no voter traffic withheld during maintenance minority')
    lab.isolated_voters.clear()
    command('MAINTENANCE-ENTER')
    lab.wait('hold quorum confirmed', lambda: lab.has(4, 'CUT-MAINTENANCE-ENTERED'), 90, holders=(4,))

    for slot in votes:
        lab.take_down(slot, cut=True)
    for slot in votes:
        lab.spawn(slot, 'reopen')
    lab.wait('voters reopened after hold', lambda: all(lab.has(s, 'holder service on') for s in votes) and
             any(lab.has(s, 'confirmed a fresh majority') for s in votes), 90)
    # Even a refused attachment burns its local holder incarnation.
    lab.spawn(6, 'probe-maintenance')
    lab.wait('another writer denied without a device after voter restart', lambda: 6 not in lab.vm, 90, holders=(6,))
    require(lab.has(6, 'CUT-MAINTENANCE-DENIED') and not lab.successor_write_calls,
            'held maintenance admitted a writer')

    command('MAINTENANCE-RESUME')
    lab.wait('wrong hold refused and exact resume verified', lambda: 4 not in lab.vm, 90, holders=(4,))
    require(lab.has(4, 'CUT-MAINTENANCE-RESUMED'), 'missing exact resume and stale-enter refusal')
    lab.spawn(5, 'write-after-recovery')
    lab.wait('other writer reads the old bytes, writes and returns', lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 9, 'missing independent kernel restart')
    if lab.opts.maintenance_stdout_full:
        lines = lab.lines[4]
        hold, = [line.split()[-1] for line in lines if line.startswith('CUT-MAINTENANCE-ENTERED ')]
        revision, = [line.split()[-1] for line in lines if line.startswith('CUT-MAINTENANCE-RESUMED ')]
        for step, outcome in (('ENTER', f'maintenance held: hold={hold} '),
                              ('STATUS', f'maintenance confirmed: revision=0 hold={hold} '),
                              ('RESUME', f'maintenance resumed: revision={revision} ')):
            require(lab.has(4, f'CUT-MAINTENANCE-STDOUT-{step} 1') and any(
                outcome in line and 'could not deliver maintenance response to stdout:' in line for line in lines),
                f'{step} did not report the exact confirmed maintenance outcome when stdout failed')
    print('PASS: quorum maintenance survived voter restart and exact resume restored access to the original blocks', flush=True)


def replace_member_disk(lab, slot, journal):
    # Replace only the member disk. Keep the original journal disk and inode.
    member = lab.opts.out / f'pool-{slot}.raw'
    member.rename(lab.opts.out / f'lost-member-{slot}.raw')
    with member.open('xb') as f:
        f.truncate(lab.opts.member_mib << 20)
    lab.disks[member] = member.stat().st_ino
    lab.spawn(slot, 'rebuild-cut', journal=journal)
    lab.wait('invalid journal refusal and interrupted offline rebuild',
             lambda: slot not in lab.vm, 90, holders=(slot,))
    require(lab.has(slot, 'CUT-REBUILD-REFUSALS') and lab.has(slot, 'CUT-MEMBER-rebuild-cut'),
            'no rebuild refusal and cut evidence')
    if slot == 6:
        require(lab.has(slot, 'CUT-REBUILD-WRONG-LEAF'), 'no refusal for a different candidate leaf')
    if lab.opts.rebuild_after_expiry:
        require(lab.has(slot, 'CUT-REBUILD-EXPIRED-IDENTITY-REFUSALS'), 'missing expired identity refusal checks')
    lab.spawn(slot, 'rebuild-resume', journal=journal)
    lab.wait('offline replay on new kernel', lambda: slot not in lab.vm, 90, holders=(slot,))
    require(lab.has(slot, 'CUT-MEMBER-rebuild-resume'), 'no offline replay receipt')
    if lab.opts.rebuild_stdout_full:
        require(lab.has(slot, 'CUT-REBUILD-STDOUT-FULL'), 'no classified offline receipt failure')
    if lab.opts.rebuild_after_expiry:
        require(lab.has(slot, 'CUT-REBUILD-EXPIRED-OFFLINE'), 'replay did not resume after expiry')


def member_rebuild(lab, votes, slot, expiry_window):
    if lab.opts.rebuild_after_expiry:
        slot = 1  # This is the slot whose holder-service leaf also expired.
    journal, = [m[1] for l in lab.lines[slot]
                if (m := re.fullmatch(rf'cluster voter {slot}: journal ID ([0-9a-f]{{64}})', l))]
    lab.spawn(4, 'write')
    lab.wait('exact original write and return', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, 'CUT-EXACT read 2 ') and lab.has(4, 'CUT-HOLDER-DONE write'), 'no original data')
    for voter in votes:
        lab.take_down(voter, cut=True)
    if lab.opts.rebuild_after_expiry:
        lab.guest_expiry_window = expiry_window
    replace_member_disk(lab, slot, journal)

    # The rebuilt voter is needed for this majority: the third voter stays down.
    majority = (slot, next(v for v in votes if v != slot))
    for voter in majority:
        lab.spawn(voter, 'reopen')
    lab.wait('new majority includes rebuilt voter',
             lambda: all(lab.has(v, 'holder service on') for v in majority) and
             any(lab.has(v, 'confirmed a fresh majority') for v in majority), 90)
    require(lab.has(slot, f'journal ID {journal}'), 'rebuild acquired a different journal identity')
    if lab.opts.rebuild_after_expiry:
        require(lab.has(slot, 'CUT-REBUILD-SERVICE-REISSUE-ACTIVE') and
                all(lab.has(v, 'CUT-CONSENSUS-REISSUE-ACTIVE') for v in majority),
                'reopened majority did not use both required reissues')
    lab.spawn(5, 'write-after-recovery')
    lab.wait('distinct writer reads the old bytes, writes and returns', lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 9, 'missing independent kernel restart')
    print('PASS: offline member rebuild kept original voter journal and recovered exact blocks', flush=True)


def roster_drift(lab, votes):
    lab.spawn(4, 'write')
    lab.wait('exact original write and return', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, 'CUT-EXACT read 2 ') and lab.has(4, 'CUT-HOLDER-DONE write'), 'no original data')
    for slot in votes:
        lab.take_down(slot, cut=True)
    lab.spawn(2, 'reject-roster')
    lab.wait('role and service drift refused without writes', lambda: 2 not in lab.vm, 90, holders=(2,))
    require(lab.has(2, 'CUT-ROSTER-DRIFT-REFUSED'), 'roster mismatch was not refused')
    for slot in votes:
        lab.spawn(slot, 'reordered-roster' if slot == 2 else 'reopen')
    lab.wait('quorum with reordered holder rows', lambda: all(lab.has(s, 'holder service on') for s in votes) and
             any(lab.has(s, 'confirmed a fresh majority') for s in votes), 90)
    lab.spawn(5, 'write-after-recovery')
    lab.wait('distinct writer reads the old bytes, writes and returns', lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 9, 'missing independent kernel restart')
    print('PASS: wrong role and service incarnation refused without writes; reordered roster recovered exact blocks', flush=True)


def reissue_grants(lab, slot, marker):
    prefix = marker + ' '
    line, = [line for line in lab.lines[slot] if line.startswith(prefix)]
    report = json.loads(line.removeprefix(prefix))
    require(report['status'] == 'confirmed' and report['source'] == 'quorum',
            f'{marker}: no quorum-confirmed grant view')
    return report['grants']


def source_return_reissue(lab, source, elected, expiry_window):
    require(source != elected, 'frame source must have a remote leader for the return wire cut')
    lab.spawn(6, 'read-source-drain', source)
    lab.wait('exact cold RXE data on the attached sink', lambda: lab.has(6, 'CUT-SOURCE-DRAIN-SINK-READY'), 90)
    require(lab.has(6, 'CUT-EXACT direct-sweep 2') and lab.roce[source, 6] and lab.roce[6, source],
            'missing direct cold data or bidirectional RXE')
    lab.cut_return_requests = True
    with lab.vm[source].stdin as commands:
        commands.write(b'STOP-SOURCE\n')
    lab.wait('source saved its drained return; source kernel still alive',
             lambda: lab.has(source, 'CUT-SOURCE-RETURN-ARM'), 90)
    require(lab.dropped_returns[elected], 'no withheld return on the elected voter')
    lab.take_down(source, cut=True)
    lab.cut_return_requests = False

    def blocked_by(expected, label):
        lab.lines[5] = []
        lab.spawn(5, 'probe-lost-reader', log_label=label)
        lab.wait(label, lambda: 5 not in lab.vm, 90, holders=(5,))
        rows = reissue_grants(lab, 5, 'CUT-CACHE-GRANTS')
        require(lab.has(5, 'CUT-LOST-READER-BLOCKS-WRITER') and
                {(row['holder'], row['serial'], row['mode'], row['recall_requested']) for row in rows} == expected,
                'wrong grant retained or a writer attached')
        return rows

    before = blocked_by({(READERS[0], 2, 'read', True), (READERS[1], 3, 'read', False)},
                        'source-and-sink-still-block-writer')
    lab.take_down(elected, cut=True)
    for voter in (1, 2, 3):
        if voter != source:
            lab.lines[voter] = []
    lab.spawn(elected, 'reopen', log_label='reopen-after-source-and-leader-cut')
    lab.wait('fresh majority after source and leader cuts', lambda: any(
             lab.has(v, 'confirmed a fresh majority') for v in (1, 2, 3) if v in lab.vm), 90)
    lab.guest_expiry_window = expiry_window
    lab.lines[source] = []
    lab.spawn(source, 'recover-return')
    lab.wait('expired source recovers its saved return without starting its voter or source',
             lambda: source not in lab.vm, 90, holders=(source,))
    indices = [m.group(1) for line in lab.lines[source]
               if (m := re.match(r'return confirmed: .* incarnation 1 grant 2 committed at index (\d+)', line))]
    require(len(indices) == 2 and indices[0] == indices[1] and
            lab.has(source, 'CUT-RETURN-CHECKPOINT-RENEWED') and
            lab.has(source, 'CUT-RETURN-REPLAY-DONE') and
            not lab.has(source, 'journal ID') and not lab.has(source, 'cluster frame source: grant '),
            'source did not recover an exact historical receipt without reopening')
    after = blocked_by({(READERS[1], 3, 'read', False)}, 'sink-still-blocks-writer')
    require(after == [row for row in before if row['holder'] == READERS[1]],
            'recovered source return changed its sink grant')
    with lab.vm[6].stdin as commands:
        commands.write(b'STOP-READER\n')
    lab.wait('independent sink confirms its drain and return', lambda: 6 not in lab.vm, 90, holders=(6,))
    require(lab.has(6, 'CUT-SINK-DONE'), 'sink did not confirm its own return')
    lab.spawn(7, 'after-idle-reader')
    lab.wait('distinct writer reads, writes and returns', lambda: 7 not in lab.vm, 120, holders=(7,))
    check_successor(lab, 7, 'after-idle-reader', lab.opts.blocks)
    require(len(lab.boot_ids) == 11, 'missing independent Linux kernel boots')
    print(f'PASS: exact source receipt {indices[0]}, independent sink return and exact successor', flush=True)


def reader_return_reissue(lab, source, elected, expiry_window):
    require(elected != source, 'need to keep the attached source alive across election')
    lab.cut_return_requests = True
    lab.spawn(6, 'read-return-crash', source)
    lab.wait('exact cold RXE read and drained reader checkpoint',
             lambda: lab.has(6, 'CUT-READER-RETURN-ARM'), 90, holders=(6,))
    require(lab.has(6, 'CUT-EXACT direct-sweep 2') and lab.roce[source, 6] and lab.roce[6, source]
            and lab.dropped_returns[elected], 'no exact cold RXE data or withheld reader return')
    before = reissue_grants(lab, 6, 'CUT-BEFORE-READER-RETURN')
    require({(row['holder'], row['serial'], row['mode'], row['recall_requested']) for row in before} ==
            {(READERS[0], 2, 'read', False), (READERS[1], 3, 'read', True)},
            'armed reader did not preserve its exact recalling grant and source')
    lab.take_down(6, cut=True)
    lab.take_down(elected, cut=True)
    lab.wait('surviving majority with the source still attached',
             lambda: any(lab.has(s, 'confirmed a fresh majority') for s in lab.vm), 90)
    lab.cut_return_requests = False
    lab.guest_expiry_window = expiry_window
    lab.spawn(6, 'recover-return')
    lab.wait('reader recovered its exact return twice without reopening',
             lambda: 6 not in lab.vm, 90, holders=(6,))
    after = reissue_grants(lab, 6, 'CUT-AFTER-READER-RETURN')
    require(after == [row for row in before if row['holder'] == READERS[0]],
            'reader recovery changed another grant')
    indices = [m.group(1) for line in lab.lines[6]
               if (m := re.match(r'return confirmed: .* incarnation 1 grant 3 committed at index (\d+)', line))]
    require(len(indices) == 2 and indices[0] == indices[1]
            and lab.has(6, 'CUT-RETURN-CHECKPOINT-RENEWED'), 'missing exact refreshed receipt')
    # The source still blocks a different writer even after the sink returns.
    lab.spawn(5, 'probe-lost-reader')
    lab.wait('source still blocks a competing writer', lambda: 5 not in lab.vm, 90, holders=(5,))
    require(lab.has(5, 'CUT-LOST-READER-BLOCKS-WRITER') and reissue_grants(lab, 5, 'CUT-CACHE-GRANTS') == after,
            'writer did not observe the original source still charged')
    lab.spawn(elected, 'reopen', log_label='reopen-before-source-return')
    lab.wait('third voter reopened', lambda: lab.has(elected, 'holder service on'), 90)
    with lab.vm[source].stdin as commands:
        commands.write(b'STOP-SOURCE\n')
    lab.wait('source confirms its own return', lambda: source not in lab.vm, 90, holders=(source,))
    require(lab.has(source, 'cluster frame source: grant returned at committed index') and
            lab.has(source, 'CUT-SOURCE-DONE'), 'no clean committed source return')
    # The source was also a voter. Reopen its exact journal before handoff.
    lab.spawn(source, 'reopen', log_label='reopen-after-reader-recovery')
    lab.wait('reopened source voter and fresh majority',
             lambda: lab.has(source, 'holder service on') and any(lab.has(s, 'confirmed a fresh majority') for s in lab.vm), 90)
    lab.spawn(7, 'after-idle-reader')
    lab.wait('distinct writer reads exact blocks and safely returns',
             lambda: 7 not in lab.vm, 120, holders=(7,))
    check_successor(lab, 7, 'after-idle-reader', lab.opts.blocks)
    require(len(lab.boot_ids) == 11, 'reader recovery did not use independent Linux boots')
    print(f'PASS: exact reader receipt {indices[0]}, independent source return and exact successor', flush=True)


def check_renewed_return(lines):
    def record(label):
        values = [bytes.fromhex(line.removeprefix(label)) for line in lines if line.startswith(label)]
        require(len(values) == 1 and len(values[0]) == 108, f'invalid {label} record')
        return values[0]

    old, new = record('CUT-RETURN-OLD '), record('CUT-RETURN-NEW ')
    require(old[:60] == new[:60] and old[84:] == new[84:],
            'refreshed return changed the scope or grant')
    round_of = lambda raw, start: int.from_bytes(raw[start:start + 8], 'little')
    require(round_of(old, 60) < round_of(new, 60) and round_of(old, 68) < round_of(new, 68)
            and round_of(old, 76) <= round_of(new, 76), 'return did not adopt a newer recall after election')
    print('HOST: same scope and grant, recall round/term/config '
          f'{tuple(round_of(old, at) for at in (60, 68, 76))} -> '
          f'{tuple(round_of(new, at) for at in (60, 68, 76))}', flush=True)


def return_recovery(lab, original_leader, expiry_window):
    lab.spawn(4, 'write-return-crash')
    lab.wait('exact write, device retired and return reply lost',
             lambda: lab.has(4, 'CUT-RETURN-CRASH-ARM'), 120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT write {lab.opts.blocks} ') and
            lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and
            lab.dropped_returns[original_leader], 'missing exact write or withheld return traffic')
    lab.take_down(4, cut=True)
    if lab.opts.return_reissue:
        for slot in (1, 2, 3):
            lab.take_down(slot, cut=True)
            lab.lines[slot] = []
        lab.guest_expiry_window = expiry_window
        lab.spawn(1, 'reopen')
        lab.wait('one current voter after writer expiry', lambda: lab.has(1, 'holder service on'), 90)
        # The next refusal must come from a real minority, not dropped TLS.
        lab.cut_return_requests = False
    elif lab.opts.return_renewal:
        lab.take_down(original_leader, cut=True)
        majority = [v for v in (1, 2, 3) if v != original_leader]
        lab.wait('new voter majority', lambda: any(lab.has(v, 'confirmed a fresh majority') for v in majority), 90)
        print(f'HOST: voter {original_leader} cut with the drained return unsent', flush=True)
        lab.cut_return_refresh = True
    lab.spawn(4, 'recover-return')
    if lab.opts.return_reissue:
        lab.wait('local reissue and checkpoint refusals',
                 lambda: lab.has(4, 'CUT-RETURN-REISSUE-REFUSED'), 60, holders=(4,))
        require(lab.has(4, 'CUT-INVALID-RETURN-REFUSED'), 'missing invalid checkpoint refusals')
        # Prove the old grant is still charged before any valid return is
        # submitted. A later timed-out proposal may legitimately commit.
        for slot in (2, 3):
            lab.spawn(slot, 'reopen')
        lab.wait('fresh quorum before minority return', lambda: any(lab.has(s, 'confirmed a fresh majority') for s in (1, 2, 3))
                 and all(lab.has(s, 'holder service on') for s in (1, 2, 3)), 90)
        lab.spawn(6, 'probe-busy')
        lab.wait('distinct writer cannot attach before return', lambda: 6 not in lab.vm, 90, holders=(6,))
        statuses = [json.loads(line) for line in lab.lines[6] if line.startswith('{')]
        require(len(statuses) == 2 and lab.has(6, 'CUT-WRITER-BUSY'),
                'missing before/after status or writer busy refusal')
        for status in statuses:
            row, = status['grants']
            require(status['status'] == 'confirmed' and row['holder'] == WRITERS[0]
                    and row['serial'] == 1 and row['recall_requested'],
                    'saved drain or busy probe changed the exact charged recalling grant')
        for slot in (2, 3):
            lab.take_down(slot, cut=True)
        commands = lab.vm[4].stdin
        commands.write(b'TRY-MINORITY-RETURN\n')
        commands.flush()
        lab.wait('minority cannot confirm the exact return',
                 lambda: lab.has(4, 'CUT-RETURN-REPLAY-UNKNOWN'), 60, holders=(4,))
        # Elect a different leader without the disk that saw the minority
        # request. Otherwise that leader may commit its timed-out proposal
        # when quorum returns and legitimately satisfy replay by receipt.
        lab.take_down(1, cut=True)
        for slot in (2, 3):
            lab.spawn(slot, 'reopen', log_label='reopen-after-minority')
        lab.wait('new leader after minority return',
                 lambda: any(lab.has(s, 'confirmed a fresh majority') for s in (2, 3))
                 and all(lab.has(s, 'holder service on') for s in (2, 3)), 90)
    else:
        lab.wait('no confirmation while replay replies are withheld',
                 lambda: lab.has(4, 'CUT-RETURN-REPLAY-UNKNOWN'), 60, holders=(4,))
    if lab.opts.return_renewal:
        require(lab.dropped_refresh > 0, 'did not withhold recall refresh before checking the saved bytes')
        lab.cut_return_refresh = False
        dropped_before = sum(lab.dropped_returns.values())
        commands = lab.vm[4].stdin
        commands.write(b'REFRESH-HELD-RETURN\n')
        commands.flush()
        lab.wait('checkpoint renewed without submitting a return',
                 lambda: lab.has(4, 'CUT-RETURN-RENEWED-WHILE-HELD'), 90, holders=(4,))
        require(sum(lab.dropped_returns.values()) > dropped_before,
                'no held return while renewing from the fresh majority')
        check_renewed_return(lab.lines[4])
    lab.cut_all_returns = False
    lab.cut_return_requests = False
    with lab.vm[4].stdin as commands:
        commands.write(b'RETRY-EXACT-RETURN\n')
    lab.wait('rebooted holder confirms exact receipt twice',
             lambda: 4 not in lab.vm, 60, holders=(4,))
    indices = [m.group(1) for line in lab.lines[4]
               if (m := re.match(r'return confirmed: .* incarnation 1 grant 1 committed at index (\d+)', line))]
    require(lab.has(4, 'CUT-INVALID-RETURN-REFUSED') and lab.has(4, 'CUT-RETURN-REPLAY-DONE') and
            len(indices) == 2 and indices[0] == indices[1],
            'no repeated receipt for the same committed index')
    lab.spawn(5, 'write-after-recovery')
    lab.wait('distinct writer reads exact blocks and safely returns',
             lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    if lab.opts.return_stdout_full:
        require(reissue_grants(lab, 4, 'CUT-RETURN-STDOUT-GRANTS') == [],
                'the return did not commit before replay after stdout failure')
        require(lab.has(4, 'CUT-RETURN-STDOUT-EXIT 1') and any(
            re.search(r'grant 1 committed at index ' + indices[0] + r' \(voter \d+\); '
                      r'could not deliver return receipt to stdout:', line)
            for line in lab.lines[4]), 'committed return did not report its receipt-delivery failure')
    require(len(lab.boot_ids) == (12 if lab.opts.return_reissue else 6),
            'writer recovery did not use independent Linux kernel boots')
    if lab.opts.return_reissue:
        require(lab.has(4, 'CUT-RETURN-CHECKPOINT-RENEWED'), 'reissue did not recover the fresh recall')
    elif lab.opts.return_renewal:
        require(lab.has(4, 'CUT-RETURN-STILL-CHARGED') and lab.has(4, 'CUT-RETURN-CHECKPOINT-RENEWED'),
                'return was not held and then renewed on the recovered holder')
    print(f'PASS: exact return receipt {indices[0]} recovered after writer kernel cut; successor exact', flush=True)


def same_dataset_peer_ram(lab, source):
    def command(text):
        serial = lab.vm[6].stdin
        serial.write(text.encode() + b'\n')
        serial.flush()

    def await_reader(marker):
        lab.wait(marker, lambda: lab.has(6, marker), 90, holders=(6,))

    def grants(slot, marker='CUT-CACHE-GRANTS', start=0):
        prefix = marker + ' '
        views = [json.loads(line.removeprefix(prefix)) for line in lab.lines[slot][start:]
                 if line.startswith(prefix)]
        require(len(views) == 1 and views[0]['status'] == 'confirmed' and views[0]['source'] == 'quorum',
                f'guest {slot}: expected one quorum-confirmed grant view')
        return views[0]['grants']

    def check_replay_grants(expected):
        marker = 'CUT-RAM-REPLAY-GRANTS'
        start = len(lab.lines[6])
        command('CHECK-REPLAY-GRANTS')
        lab.wait('quorum-confirmed replay grant view',
                 lambda: any(line.startswith(marker + ' ') for line in lab.lines[6][start:]),
                 90, holders=(6,))
        observed = grants(6, marker, start)
        require(observed == expected, f'expected grants {expected}, got {observed}')
        print(f'{marker} {json.dumps(observed)}', flush=True)

    def probe(action, src, hit):
        before, traffic = lab.roce.copy(), lab.traffic.copy()
        at = len(lab.lines[6])
        command(action)
        marker = f'CUT-DATASET-RAM-EXACT {action}'
        lab.wait(marker, lambda: marker in lab.lines[6][at:], 90, holders=(6,))
        forward = lab.roce[src, 6] - before[src, 6]
        reverse = lab.roce[6, src] - before[6, src]
        require((lab.roce == before) if hit else (forward > 0 and reverse > 0),
                f'{action}: unexpected RXE traffic {forward}/{reverse}')
        require(any(lab.traffic[s, 6] > traffic[s, 6] for s in (1, 2, 3)),
                f'{action}: no voter response')
        print(f'{action}: {forward}/{reverse} RXE datagrams', flush=True)

    def stop_source(src):
        with lab.vm[src].stdin as commands:
            commands.write(b'STOP-SOURCE\n')
        lab.wait(f'source {src} return', lambda: src not in lab.vm, 90, holders=(src,))
        require(lab.has(src, 'cluster frame source: grant returned at committed index') and
                lab.has(src, 'CUT-SOURCE-DONE'), f'source {src} did not return')

    def timed(action, src, hit, count):
        at = len(lab.lines[6])
        probe(action, src, hit)
        lines = [line for line in lab.lines[6][at:] if line.startswith('CUT-RAM-SAMPLES ')]
        require(len(lines) == 1, f'{action}: missing or duplicate sample line')
        ns = [int(x) for x in lines[0].split()[1:]]
        require(len(ns) == count and min(ns) > 0, f'{action}: invalid exact-sample count')
        print(f'{action}: elapsed_ms={sum(ns)/1e6:.3f} samples_ns={ns}', flush=True)
        return sum(ns)

    def reopen_voter(src):
        lab.spawn(src, 'reopen-minority')
        lab.wait(f'voter {src} reopened without a source', lambda: lab.has(src, 'holder service on'), 90)

    await_reader('CUT-DATASET-RAM-OWNER')
    if lab.opts.peer_ram_timing:
        owner_ns = timed('TIME-OWNER-FIRST', source, False, 1)
    else:
        probe('READ-OWNER-COLD', source, False)
    if lab.opts.peer_ram_replace_limit:
        command('REPLACE-RAM-LIMIT')
        await_reader('CUT-DATASET-RAM-LIMIT-REPLACED')
    if lab.opts.peer_ram_change_count:
        require(lab.has(6, 'CUT-RAM-INITIALIZED'), 'peer cache fixture did not initialize the host policy')
        command('CHECK-RAM-COUNT-BUSY')
        await_reader('CUT-RAM-COUNT-BUSY')
    command('START-CONTENDER')
    await_reader('CUT-DATASET-RAM-BYPASSED')
    if lab.opts.peer_ram_timing:
        contender_ns = timed('TIME-CONTENDER-FIRST', SECOND_SOURCE, False, 1)
        # Reverse the order in pair two. READ-BOTH separately checks overlap.
        for readers in (('OWNER', 'CONTENDER'), ('CONTENDER', 'OWNER')):
            for reader in readers:
                if reader == 'OWNER':
                    owner_ns += timed('TIME-OWNER-REPEAT', source, True, 16)
                else:
                    contender_ns += timed('TIME-CONTENDER-REPEAT', SECOND_SOURCE, False, 16)
        print(f'RAM-READ-TOTAL exact_per_reader=33 owner_ms={owner_ns/1e6:.3f} '
              f'contender_ms={contender_ns/1e6:.3f}', flush=True)
    before, traffic = lab.roce.copy(), lab.traffic.copy()
    started = time.monotonic()
    command('READ-BOTH')
    await_reader('CUT-DATASET-RAM-EXACT READ-BOTH')
    overlap_ms = (time.monotonic() - started) * 1000
    require(lab.roce[SECOND_SOURCE, 6] > before[SECOND_SOURCE, 6] and
            lab.roce[6, SECOND_SOURCE] > before[6, SECOND_SOURCE],
            'overlapping bypassed reader did not fetch over RXE')
    require(any(lab.traffic[s, 6] > traffic[s, 6] for s in (1, 2, 3)),
            'overlapping readers received no voter response')
    print(f'READ-BOTH: {overlap_ms:.3f} ms, exact direct reads overlapped', flush=True)
    probe('READ-CONTENDER-COLD', SECOND_SOURCE, False)
    probe('READ-CONTENDER-REPEAT', SECOND_SOURCE, False)
    probe('READ-OWNER-WARM', source, True)
    started = time.monotonic()
    lost = None
    if lab.opts.peer_ram_process_loss:
        command('KILL-CACHE-OWNER')
        await_reader('CUT-DATASET-RAM-OWNER-KILLED')
        prior = [row for row in grants(6) if row['holder'] == READERS[1]]
        require(len(prior) == 1 and prior[0]['mode'] == 'read' and not prior[0]['recall_requested'],
                'lost cache owner did not hold an open read grant')
        lost = prior[0]
    else:
        command('RETURN-OWNER')
        await_reader('CUT-DATASET-RAM-OWNER-RETURNED')
    if lab.opts.peer_ram_timing:
        print(f'RAM-OWNER-RETURN elapsed_ms={(time.monotonic() - started)*1000:.3f}', flush=True)
    probe('READ-CONTENDER-AFTER-RETURN', SECOND_SOURCE, False)
    if lab.opts.peer_ram_change_count:
        command('CHANGE-RAM-COUNT-DRAINED')
        await_reader('CUT-RAM-COUNT-DRAINED')
    stop_source(source)
    if lab.opts.peer_ram_all_voters:
        command('RETURN-CONTENDER')
        await_reader('CUT-DATASET-RAM-CONTENDER-RETURNED')
        stop_source(SECOND_SOURCE)
        # Return both sources first. Losing them with an open grant would
        # make the final writer refusal ambiguous.
        voters = (source, SECOND_SOURCE, SUCCESSOR_SOURCE)
        for slot in (source, SECOND_SOURCE):
            lab.spawn(slot, 'reopen', log_label='before-ram-replay')
        lab.wait('all three original voters online before the replay cut',
                 lambda: all(lab.has(slot, 'holder service on') for slot in voters), 120)
        expected = [lost] if lost is not None else []
        check_replay_grants(expected)
        for slot in voters:
            lab.take_down(slot, cut=True)
        require(not any(slot in lab.vm for slot in voters), 'a voter survived the full replay cut')
        print('HOST: all three voter kernels cut after peer reader and source return checks', flush=True)
        for slot in (source, SECOND_SOURCE):
            lab.spawn(slot, 'reopen', log_label='after-ram-replay')
        lab.wait('new majority replayed the original journals',
                 lambda: any(lab.has(s, 'confirmed a fresh majority') for s in (source, SECOND_SOURCE)), 120)
        check_replay_grants(expected)
        lab.spawn(SUCCESSOR_SOURCE, 'source', log_label='source-after-ram-replay')
    else:
        reopen_voter(source)
        lab.take_down(SUCCESSOR_SOURCE, cut=True)
        lab.wait('two remaining voters elected after cutting independent voter',
                 lambda: any(lab.has(s, 'confirmed a fresh majority') for s in (source, SECOND_SOURCE)), 90)
        lab.spawn(SUCCESSOR_SOURCE, 'source')
    lab.wait('successor source grant',
             lambda: lab.has(SUCCESSOR_SOURCE, 'cluster frame source: grant '), 60)
    command('START-SUCCESSOR')
    await_reader('CUT-DATASET-RAM-REUSED')
    probe('READ-SUCCESSOR-COLD', SUCCESSOR_SOURCE, False)
    probe('READ-SUCCESSOR-WARM', SUCCESSOR_SOURCE, True)
    if lab.opts.peer_ram_all_voters:
        command('RETURN-SUCCESSOR')
    else:
        probe('READ-CONTENDER-AFTER-SUCCESSOR', SECOND_SOURCE, False)
        command('RETURN-BOTH')
    lab.wait('all surviving reader returns', lambda: 6 not in lab.vm, 90, holders=(6,))
    require(lab.has(6, 'CUT-DATASET-RAM-DONE'), 'a surviving reader did not return')

    stop_source(SUCCESSOR_SOURCE)
    if not lab.opts.peer_ram_all_voters:
        reopen_voter(SUCCESSOR_SOURCE)
        stop_source(SECOND_SOURCE)
    if lost is not None:
        lab.spawn(7, 'probe-lost-reader')
        lab.wait('writer refused by the lost reader alone', lambda: 7 not in lab.vm, 120, holders=(7,))
        require(lab.has(7, 'CUT-LOST-READER-BLOCKS-WRITER') and grants(7) == [lost],
                f'expected only original read grant {lost} after surviving grants returned')
        print(f'PASS: local RAM reused after SIGKILL; lost reader grant {lost["serial"]} still blocked the writer',
              flush=True)
        return
    lab.spawn(7, 'write')
    lab.wait('writer after detached witness readers', lambda: 7 not in lab.vm, 120, holders=(7,))
    require(lab.has(7, f'CUT-EXACT write {lab.opts.blocks} ') and
            lab.has(7, f'CUT-EXACT read {lab.opts.blocks} ') and
            lab.has(7, 'CUT-HOLDER-DONE write'),
            'writer did not publish and return after overlapping readers')
    print('PASS: same-dataset readers overlapped, reused one host cache, and released writer progress',
          flush=True)


def geometry_media(path):
    whole, body = hashlib.sha256(), hashlib.sha256()
    label = 256 << 10
    size = path.stat().st_size
    require(size == 192 << 20, 'wrong geometry test member capacity')
    with path.open('rb') as f:
        label_bytes = f.read(label)
        require(len(label_bytes) == label, 'short import label read')
        whole.update(label_bytes)
        remain = size - 2*label
        while remain:
            block = f.read(min(remain, 1 << 20))
            require(len(block) > 0, 'short media read')
            remain -= len(block)
            body.update(block)
            whole.update(block)
        label_bytes = f.read(label)
        require(len(label_bytes) == label and f.tell() == size and not f.read(1), 'short or changed export label region')
        whole.update(label_bytes)
    print(f'HOST: media {path.name} whole={whole.hexdigest()} outside-labels={body.hexdigest()}', flush=True)
    return body.digest()


def geometry_check(lab, votes, leader):
    opts = lab.opts
    lab.spawn(4, 'write')
    lab.wait('initial writer flush and grant return', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT write {opts.blocks} ') and lab.has(4, f'CUT-EXACT read {opts.blocks} ')
            and lab.has(4, 'CUT-HOLDER-DONE write'), 'no exact initial holder')
    for slot in votes:
        lab.take_down(slot, cut=True)
        lab.lines[slot] = []
    member = opts.out / 'pool-1.raw'
    before_cleanup = geometry_media(member)
    # The cut leaves an ACTIVE label with no reachable owner. Use the already
    # checked resize refusal to acquire and release the ordinary import owner.
    lab.spawn(1, 'geometry-local')
    lab.wait('offline import and clean release', lambda: 1 not in lab.vm, 100, holders=(1,))
    prep = [line for line in lab.lines[1] if line.startswith('CUT-LOCAL-RESIZE ')]
    require(prep == ['CUT-LOCAL-RESIZE 134217728 1 quorum', 'CUT-LOCAL-RESIZE 33554432 1 quorum'],
            f'expected import cleanup without accepted resize: {prep}')
    prior = geometry_media(member)
    require(prior == before_cleanup, 'preparing an offline member changed dependency bytes')
    lab.spawn(1, 'snapshot-local')
    lab.wait('offline snapshot command', lambda: 1 not in lab.vm, 100, holders=(1,))
    found = [line for line in lab.lines[1] if line.startswith('CUT-LOCAL-SNAPSHOT ')]
    require(len(found) == 1, 'missing offline snapshot witness')
    after = geometry_media(member)
    unchanged = prior == after
    print(f'HOST: offline snapshot outside labels unchanged={unchanged}', flush=True)
    require(found == ['CUT-LOCAL-SNAPSHOT 1 quorum'], f'expected quorum refusal: {found}')
    require(lab.has(1, 'CUT-LOCAL-SNAPSHOT-NOT-SELECTED'), 'refused snapshot was selected or inventory failed')
    lab.spawn(1, 'rollback-local')
    lab.wait('offline rollback command', lambda: 1 not in lab.vm, 100, holders=(1,))
    found = [line for line in lab.lines[1] if line.startswith('CUT-LOCAL-ROLLBACK ')]
    rollback_unchanged = after == geometry_media(member)
    print(f'HOST: offline rollback outside labels unchanged={rollback_unchanged}', flush=True)
    require(found == ['CUT-LOCAL-ROLLBACK 1 quorum'], f'expected rollback quorum refusal: {found}')
    require(lab.has(1, 'CUT-LOCAL-ROLLBACK-INVENTORY-EXACT'), 'snapshot inventory did not survive rollback refusal')
    for slot in votes:
        lab.lines[slot] = []
        lab.spawn(slot, 'reopen')
    lab.wait('original quorum on unchanged member paths', lambda: leader() and all(lab.has(s, 'holder service on') for s in votes), 120)
    lab.spawn(7, 'after-idle-reader')
    lab.wait('new Linux writer', lambda: 7 not in lab.vm, 120, holders=(7,))
    check_successor(lab, 7, 'after-idle-reader', opts.blocks)
    require(len(lab.boot_ids) == 11, f'missing distinct boots: {lab.boot_ids}')
    require(unchanged, 'snapshot refusal changed media outside the import/export labels')
    require(rollback_unchanged, 'rollback refusal changed media outside the import/export labels')
    print('PASS: offline local resize, snapshot and rollback refused; same three voters, 64 MiB Linux capacity, exact data, later writer and grant return', flush=True)


def source_state_missing(lab, votes, leader):
    source = SOURCE_SLOT
    lab.take_down(source, cut=True)
    lab.spawn(source, 'source')
    lab.wait('live source grant', lambda: lab.has(source, 'cluster frame source: grant '), 90)
    journal, = [line for line in lab.lines[source] if line.startswith(f'cluster voter {source}: journal ID ')]
    lab.spawn(5, 'probe-source-grant')
    lab.wait('confirm grant before cutting the source', lambda: 5 not in lab.vm, 90, holders=(5,))
    before = reissue_grants(lab, 5, 'CUT-CACHE-GRANTS')
    require(len(before) == 1 and before[0]['holder'] == READERS[0] and before[0]['mode'] == 'read',
            'expected a committed source grant before the cut')

    for slot in votes:
        lab.take_down(slot, cut=True)
        lab.lines[slot] = []
    lab.spawn(1, 'reopen')
    lab.wait('first voter reopens', lambda: lab.has(1, 'holder service on'), 90)
    lab.spawn(source, 'reopen-source-state-missing')
    lab.wait('second voter reopens and restores quorum without source state',
             lambda: lab.has(source, 'CUT-SOURCE-STATE-STILL-MISSING') and leader(), 90, holders=(source,))
    require(journal in lab.lines[source] and lab.has(source, 'CUT-SOURCE-STATE-STRICT-REFUSED') and
            lab.has(source, 'optional frame source disabled: missing holder state directory') and
            not lab.has(source, 'cluster frame source: grant '), 'unexpected source or journal outcome')
    lab.spawn(6, 'probe-lost-reader')
    lab.wait('new writer refuses with the source grant still allocated', lambda: 6 not in lab.vm, 90, holders=(6,))
    require(lab.has(6, 'CUT-LOST-READER-BLOCKS-WRITER') and reissue_grants(lab, 6, 'CUT-CACHE-GRANTS') == before and
            set(lab.vm) == {1, source} and len(lab.boot_ids) == 9,
            'the recovered majority changed the outstanding source grant')
    print('PASS: missing source state did not stop voter quorum or release the original source grant', flush=True)


def source_client_only(lab, leader):
    source = SOURCE_SLOT
    lab.take_down(source, cut=True)
    lab.spawn(source, 'reopen-source-client-only')
    lab.wait('source credential refusal or erroneous source grant',
             lambda: lab.has(source, 'CUT-CLIENT-ONLY-SOURCE-REFUSED') or
                     lab.has(source, 'cluster frame source: grant '), 90)
    if lab.has(source, 'cluster frame source: grant '):
        lab.spawn(5, 'probe-source-grant')
        lab.wait('inspect the reserved source grant', lambda: 5 not in lab.vm, 90, holders=(5,))
        require(any(row['holder'] == READERS[0] for row in reissue_grants(lab, 5, 'CUT-CACHE-GRANTS')),
                'source logged a grant not present in the committed view')
        raise RuntimeError('client-only certificate passed preflight and reserved a frame-source read grant')
    lab.wait('same voter reopens without the invalid frame route',
             lambda: lab.has(source, 'holder service on') and leader(), 90)
    lab.spawn(5, 'write-after-recovery')
    lab.wait('fresh writer serves exact data without a stranded source grant',
             lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(len(lab.boot_ids) == 6 and not lab.roce and not lab.has(source, 'cluster frame source: grant '),
            'unexpected source activity or missing independent kernel boot')
    print('PASS: frame-source preflight and reopen refuse a client-only leaf; exact ublk writer follows', flush=True)


def source_route_expiry(lab, votes, leader, expiry_window):
    source = SOURCE_SLOT
    lab.spawn(4, 'write')
    lab.wait('initial writer returned with exact data', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and lab.has(4, 'CUT-HOLDER-DONE write'),
            'no initial exact writer data and committed return')

    lab.take_down(source, cut=True)
    lab.lines[source] = []
    lab.spawn(source, 'source')
    lab.wait('current route preflight and real source grant',
             lambda: lab.has(source, 'CUT-CURRENT-SOURCE-PREFLIGHT') and
                     lab.has(source, 'cluster frame source: grant '), 90)
    with lab.vm[source].stdin as commands:
        commands.write(b'STOP-SOURCE\n')
    lab.wait('current source stops and returns', lambda: source not in lab.vm, 90, holders=(source,))
    require(lab.has(source, 'cluster frame source: grant returned at committed index') and
            lab.has(source, 'CUT-SOURCE-DONE'), 'current source route did not cleanly return')
    evidence = 'cluster voter 2: journal ID '
    journal, = [line for line in lab.lines[source] if line.startswith(evidence)]
    for slot in votes:
        if slot in lab.vm:
            lab.take_down(slot, cut=True)
        lab.lines[slot] = []

    lab.guest_expiry_window = expiry_window
    other = next(s for s in votes if s != source)
    lab.spawn(other, 'reopen')
    lab.wait('one healthy voter after frame route expiry', lambda: lab.has(other, 'holder service on'), 90)
    lab.lone_probe = other
    lab.spawn(6, 'probe')
    lab.wait('one voter refuses attachment and status', lambda: 6 not in lab.vm, 90, holders=(6,))
    lab.lone_probe = None
    require(lab.has(6, 'CUT-LONE-REFUSED') and lab.lone_acquire_fin and not leader(),
            'no completed acquisition send and refusal at the lone voter')
    lab.spawn(source, 'reopen-expired-source-route')
    lab.wait('same voter journal joins quorum without expired optional route',
             lambda: lab.has(source, 'CUT-EXPIRED-SOURCE-ROUTE-NO-LISTENER') and leader(), 90)
    require(journal in lab.lines[source] and lab.has(source, 'CUT-EXPIRED-SOURCE-STRICT-REFUSED') and
            lab.has(source, 'CUT-WRONG-SOURCE-KEY-REFUSED') and
            lab.has(source, f'frame {lab.opts.source_route_expiry} certificate expired; no grant returned') and
            not lab.has(source, 'cluster frame source: grant '),
            'wrong journal, certificate, or frame source outcome')
    lab.spawn(5, 'write-after-recovery')
    lab.wait('successor completes exact I/O with the reopened voter required',
             lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(set(lab.vm) == {other, source} and len(lab.boot_ids) == 9,
            'did not use the exact two-voter majority and independent kernel boots')
    print(f'PASS: expired {lab.opts.source_route_expiry} disabled only the source route; '
          'original voter quorum and exact successor I/O recovered', flush=True)


def credential_expiry(lab, votes, leader, expiry_window):
    operator = lab.opts.operator_expiry
    endpoint = lab.opts.consensus_expiry or lab.opts.service_expiry
    role = ('consensus' if lab.opts.consensus_expiry else 'service' if lab.opts.service_expiry else
            'operator' if operator else 'holder')
    if operator:
        lab.spawn(6, 'probe-operator-current')
        lab.wait('current operator confirmed status', lambda: 6 not in lab.vm, 90, holders=(6,))
        require(lab.has(6, 'CUT-OPERATOR-CURRENT'), 'operator not usable before expiry')
        lab.lines[6] = []
    lab.spawn(4, 'write')
    lab.wait('initial writer returned', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT write {lab.opts.blocks} ') and
            lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and lab.has(4, 'CUT-HOLDER-DONE write'),
            'no acknowledged initial data and grant return before expiry')

    if operator:
        lab.spawn(6, 'operator-hold')
        lab.wait('operator holds acquisition before the cut', lambda: 6 not in lab.vm, 90, holders=(6,))
        holds = [line.split()[1] for line in lab.lines[6] if line.startswith('CUT-OPERATOR-HOLD ')]
        require(len(holds) == 1 and holds[0].isdigit(), 'missing exact committed hold')
        hold = holds[0]

    for slot in votes:
        lab.take_down(slot, cut=True)
        lab.lines[slot] = []
    # Each new kernel checks its own wall clock before starting TideFS.
    lab.guest_expiry_window = expiry_window
    print(f'HOST: restarting every kernel after {role} expiry (window {expiry_window})', flush=True)
    healthy = votes[:2] if endpoint else votes
    for slot in healthy:
        lab.spawn(slot, 'reopen')
    lab.wait(f'recovered quorum despite {role} expiry',
             lambda: leader() and all(lab.has(s, 'holder service on') for s in healthy), 120)
    if endpoint:
        lab.spawn(3, f'probe-expired-{role}')
        lab.wait(f'expired slot refused local {role} identity', lambda: 3 not in lab.vm, 90, holders=(3,))
        require(lab.has(3, f'CUT-EXPIRED-{role.upper()}-REFUSED'), 'missing local endpoint expiry refusal')
        cut = leader()
        lab.take_down(cut, cut=True)
        lab.spawn(6, 'probe')
        lab.wait('a lone current voter cannot acquire or confirm status', lambda: 6 not in lab.vm, 90, holders=(6,))
        require(lab.has(6, 'CUT-LONE-REFUSED'), 'expired endpoint did not leave the original majority requirement intact')
        # Restart both so only a new majority observation satisfies readiness.
        for slot in healthy:
            if slot in lab.vm:
                lab.take_down(slot, cut=True)
            lab.spawn(slot, 'reopen', log_label='reopen-after-minority')
        lab.wait('original majority restored',
                 lambda: leader() and all(lab.has(s, 'holder service on') for s in healthy), 120)
    else:
        lab.spawn(6, f'probe-expired-{role}')
        lab.wait(f'expired {role} refused', lambda: 6 not in lab.vm, 90, holders=(6,))
        require(lab.has(6, f'CUT-EXPIRED-{role.upper()}-REFUSED'), 'missing exact expiry refusal')
    if operator:
        live = leader()
        for slot in votes:
            if slot != live:
                lab.take_down(slot, cut=True)

        def probe(mode, marker):
            lab.spawn(6, mode)
            lab.wait('operator awaits exact hold', lambda: lab.has(6, 'CUT-OPERATOR-NEED-HOLD'), 45, holders=(6,))
            lab.vm[6].stdin.write(f'{hold}\n'.encode())
            lab.vm[6].stdin.flush()
            lab.wait(mode, lambda: 6 not in lab.vm, 120, holders=(6,))
            require(lab.has(6, marker), f'{mode} did not confirm the expected outcome')

        probe('operator-reissued-minority', 'CUT-OPERATOR-REISSUE-MINORITY')
        lab.take_down(live, cut=True)
        for slot in votes:
            lab.spawn(slot, 'reopen', log_label='reopen-operator-majority')
        lab.wait('fresh majority restored for operator reissue',
                 lambda: leader() and all(lab.has(s, 'holder service on') for s in votes), 120)
        probe('operator-reissued-majority', 'CUT-OPERATOR-REISSUE-RESUMED')

    lab.spawn(5, 'write-after-recovery')
    lab.wait('healthy holder returned after exact successor I/O', lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    print(f'PASS: an expired {role} could not act and did not stop voter restart or exact successor I/O', flush=True)


def advance_clock(lab, slots, expiry_window, retiring=()):
    after, before = expiry_window
    lab.wait('guests ready to advance their clocks',
             lambda: all(lab.has(s, 'CUT-LIVE-CLOCK-READY') for s in slots), 30, holders=retiring)
    for slot in slots:
        vm = lab.vm[slot]
        vm.stdin.write(f'CLOCK {after}:{before}\n'.encode())
        vm.stdin.flush()

    def advanced(slot):
        for line in lab.lines.get(slot, ()):
            match = re.fullmatch(r'CUT-EXPIRY-CLOCK (\d+) (\d+) (\d+)', line)
            if match and (lo := int(match[2])) == after and (hi := int(match[3])) == before:
                if lo < int(match[1]) < hi:
                    return True
        return False

    lab.wait('guests observed the certificate expiry window',
             lambda: all(advanced(s) for s in slots), 10, holders=retiring)


def live_consensus_expiry(lab, elected, expiry_window):
    # Keep only a current voter and slot 3 connected, with the existing
    # leader unchanged. Warm the streams with committed block I/O.
    current = elected if elected in (1, 2) else 1
    lab.isolated_voters.add(3 - current)
    lab.spawn(4, 'write')
    lab.wait('initial writer returned with slot 3 in the majority', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and lab.has(4, 'CUT-HOLDER-DONE write'),
            'no exact initial write through the pair')
    advance_clock(lab, (1, 2, 3), expiry_window)
    lab.spawn(6, 'probe')
    advance_clock(lab, (6,), expiry_window, retiring=(6,))
    lab.wait('expired pair cannot grant a writer or confirm status', lambda: 6 not in lab.vm, 90, holders=(6,))
    require(lab.has(6, 'CUT-LONE-REFUSED'), 'expired pair did not fail closed')
    lab.isolated_voters.clear()
    lab.isolated_voters.add(3)
    lab.spawn(5, 'write-after-recovery')
    advance_clock(lab, (5,), expiry_window, retiring=(5,))
    lab.wait('two current voters recover exact I/O', lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    print('PASS: cached voter streams did not count the expired credential; current majority served exact I/O', flush=True)


def live_leader_expiry(lab, elected, expiry_window):
    service = lab.opts.live_service_expiry
    role = 'holder-service' if service else 'consensus'
    require(elected == 1, f'slot 1 must lead with its short-lived {role} certificate')
    lab.spawn(4, 'write')
    lab.wait('initial writer returned through slot 1', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, 'CUT-LIVE-LEADER-BEFORE 1') and
            lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and lab.has(4, 'CUT-HOLDER-DONE write'),
            'no confirmed short-lived leader and exact initial write')
    retiring = (1,) if service else ()
    advance_clock(lab, (1, 2, 3), expiry_window, retiring=retiring)
    lab.spawn(5, 'write-after-recovery')
    advance_clock(lab, (5,), expiry_window, retiring=retiring + (5,))
    lab.wait('exact successor I/O through a different leader',
             lambda: all(s not in lab.vm for s in retiring + (5,)), 120, holders=retiring + (5,))
    if service:
        require(lab.has(1, 'CUT-LIVE-SERVICE-RETIRED'), 'voter with expired holder service did not retire')
    else:
        require(set(lab.vm) == {1, 2, 3}, 'consensus expiry test did not preserve all original boots')
    require(lab.has(5, 'CUT-LIVE-LEADER-AFTER'), 'successor did not confirm a current leader')
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    print(f'PASS: after leader {role} expiry the unchanged peers elected and served exact I/O', flush=True)


def client_service_expiry(lab, expiry_window):
    lab.spawn(4, 'write')
    lab.wait('initial writer returned before client clock advance', lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and lab.has(4, 'CUT-HOLDER-DONE write'),
            'no exact initial write before the client-only expiry')

    # Keep slot 1's TLS listener reachable but leave the fresh quorum on
    # slots 2 and 3. Only the new holder observes the expired service leaf.
    lab.split_raft_source = 1
    lab.spawn(5, 'write-after-recovery')
    advance_clock(lab, (5,), expiry_window, retiring=(5,))
    lab.wait('fresh holder routed around its expired service peer', lambda: 5 not in lab.vm, 120, holders=(5,))
    require(set(lab.vm) == {1, 2, 3} and lab.source_raft_drops > 0,
            'client-only expiry did not preserve the isolated voter and current quorum')
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    print('PASS: a fresh holder skipped an expired TLS service route and the current majority served exact I/O', flush=True)


def recover_consensus_reissue(lab, expiry_window):
    lab.spawn(4, 'write')
    lab.wait('initial writer returns with original consensus credentials', lambda: 4 not in lab.vm,
             120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and lab.has(4, 'CUT-HOLDER-DONE write'),
            'missing initial durable ublk data and return')
    journals = {slot: next(line for line in lab.lines[slot] if 'journal ID ' in line)
                for slot in (1, 2)}
    for slot in (1, 2, 3):
        lab.take_down(slot, cut=True)
    lab.guest_expiry_window = expiry_window
    lab.spawn(1, 'reopen-consensus-reissue')
    lab.wait('first renewed consensus credential and original holder service',
             lambda: lab.has(1, 'holder service on'), 90)
    require(lab.has(1, 'CUT-CONSENSUS-REISSUE-PREFLIGHT'), 'missing consensus identity refusal checks')
    lab.spawn(5, 'probe', log_label='renewed-consensus-minority')
    lab.wait('one renewed voter cannot serve a writer or confirm status', lambda: 5 not in lab.vm,
             90, holders=(5,))
    require(lab.has(5, 'CUT-LONE-REFUSED'), 'one renewed consensus voter reported authority')
    lab.spawn(2, 'reopen')
    lab.wait('two renewed voters confirm a fresh majority',
             lambda: lab.has(2, 'holder service on') and any(
                 lab.has(s, 'confirmed a fresh majority') for s in (1, 2)), 90)
    require(all(line in lab.lines[slot] and lab.has(slot, 'CUT-CONSENSUS-REISSUE-ACTIVE')
                for slot, line in journals.items()), 'a voter changed journal identity or skipped the active credential')
    lab.spawn(5, 'write-after-recovery')
    lab.wait('exact successor I/O and return through the renewed majority',
             lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(set(lab.vm) == {1, 2} and len(lab.boot_ids) == 8,
            'the original third voter did not stay offline or test missed a kernel restart')
    print('PASS: two reissued consensus leaves restored the original majority after expiry and served exact ublk I/O', flush=True)


def recover_service_reissue(lab, expiry_window):
    lab.spawn(4, 'write')
    lab.wait('initial writer returned with the original service credentials',
             lambda: 4 not in lab.vm, 120, holders=(4,))
    require(lab.has(4, f'CUT-EXACT read {lab.opts.blocks} ') and lab.has(4, 'CUT-HOLDER-DONE write'),
            'missing initial durable ublk data and return')
    journals = {slot: next(line for line in lab.lines[slot] if 'journal ID ' in line)
                for slot in (1, 2)}
    for slot in (1, 2, 3):
        lab.take_down(slot, cut=True)
        lab.lines[slot] = []
    lab.guest_expiry_window = expiry_window
    lab.renewed_service_only = True
    lab.spawn(1, 'reopen-service-reissue')
    lab.wait('post-expiry service preflight and original journal reopen',
             lambda: lab.has(1, 'holder service on'), 90)
    require(lab.has(1, 'CUT-SERVICE-REISSUE-PREFLIGHT'), 'no refusal and reissue checks before reopen')
    lab.spawn(5, 'probe', log_label='renewed-service-minority')
    lab.wait('one renewed voter cannot serve a writer or confirm status', lambda: 5 not in lab.vm,
             90, holders=(5,))
    require(lab.has(5, 'CUT-LONE-REFUSED'), 'one renewed voter reported authority')
    lab.spawn(2, 'source' if lab.opts.rxe_root else 'reopen')
    lab.wait('renewed service on the elected original voter',
             lambda: lab.has(1, 'confirmed a fresh majority') and lab.has(2, 'holder service on'), 90)
    require(all(line in lab.lines[slot] for slot, line in journals.items()), 'a voter changed journal identity')
    if lab.opts.rxe_root:
        lab.wait('source grant through the renewed holder service',
                 lambda: lab.has(2, 'cluster frame source: grant '), 90)
        lab.spawn(6, 'read-source-drain', 2)
        lab.wait('cold reader pairs through the renewed service and reads direct RXE data',
                 lambda: lab.has(6, 'CUT-SOURCE-DRAIN-SINK-READY'), 90)
        require(lab.has(6, 'CUT-EXACT direct-sweep 2') and lab.roce[2, 6] and lab.roce[6, 2],
                'no exact cold RXE data after pairing through the renewed service')
        with lab.vm[6].stdin as commands:
            commands.write(b'STOP-READER\n')
        lab.wait('reader independently drains and returns', lambda: 6 not in lab.vm, 90, holders=(6,))
        require(lab.has(6, 'CUT-SINK-DONE'), 'no confirmed sink return through the renewed service')
        # Stop just the source worker by asking its colocated voter to drain.
        # Quorum is still live while that return commits. Reopen that same
        # voter's journal without the optional source before the next attach.
        with lab.vm[2].stdin as commands:
            commands.write(b'STOP-SOURCE\n')
        lab.wait('source independently drains and returns', lambda: 2 not in lab.vm, 90, holders=(2,))
        require(lab.has(2, 'CUT-SOURCE-DONE'), 'no confirmed source return through the renewed service')
        lab.lines[2] = []
        lab.spawn(2, 'reopen', log_label='reopen-after-source-return')
        lab.wait('source voter listening again without the optional worker',
                 lambda: lab.has(2, 'holder service on'), 90)
        require(journals[2] in lab.lines[2], 'source stop changed the voter journal identity')
    lab.lines[5] = []
    lab.spawn(5, 'write-after-recovery')
    lab.wait('exact successor I/O and return through the renewed service',
             lambda: 5 not in lab.vm, 120, holders=(5,))
    check_successor(lab, 5, 'write-after-recovery', lab.opts.blocks)
    require(lab.has(5, 'CUT-RENEWED-SERVICE-CONFIRMED') and
            {dst for dst, _ in lab.successor_write_calls} == {1}, 'writer escaped the renewed route')
    require(len(lab.boot_ids) == (10 if lab.opts.rxe_root else 8),
            'missing distinct guest boots across the original journal restart')
    print('PASS: renewed the original service after expiry without changing its seal or quorum; exact ublk I/O used only the renewed route', flush=True)


def invalid_ram_pipe(lab, source):
    def grants(marker):
        prefix = marker + ' '
        [line] = [row for row in lab.lines[6] if row.startswith(prefix)]
        report = json.loads(line.removeprefix(prefix))
        require(report['status'] == 'confirmed' and report['source'] == 'quorum',
                'expected a quorum-confirmed grant view')
        return report['grants']

    lab.spawn(6, 'read-invalid-ram-pipe', source)
    lab.wait('reader device or diagnostic block',
             lambda: lab.has(6, 'CUT-INVALID-RAM-READY FIRST') or
                     lab.has(6, 'CUT-INVALID-RAM-PIPE-BLOCKED'), 90, holders=(6,))
    before = grants('CUT-INVALID-RAM-BEFORE')
    reader = [row for row in before if row['holder'] == READERS[1]]
    require(len(reader) == 1 and reader[0]['mode'] == 'read' and
            len(before) == 2, 'missing exact reader and source grants')
    if lab.has(6, 'CUT-INVALID-RAM-PIPE-BLOCKED'):
        require(lab.opts.invalid_ram_pipe == 'control' and not lab.roce,
                'invalid policy blocked a granted reader on stderr')
        print('CONTROL: reader blocked on the full pipe with a live grant and no disk or RXE payload', flush=True)
        return
    require(lab.opts.invalid_ram_pipe == 'check', 'unfixed control unexpectedly attached')
    for phase in ('FIRST', 'REPEAT'):
        lab.wait(phase + ' read ready', lambda: lab.has(6, f'CUT-INVALID-RAM-READY {phase}'), 90, holders=(6,))
        frames = lab.roce.copy()
        lab.vm[6].stdin.write(f'{phase}\n'.encode())
        lab.vm[6].stdin.flush()
        lab.wait(phase + ' exact direct read', lambda: lab.has(6, f'CUT-INVALID-RAM-EXACT {phase}'), 90, holders=(6,))
        tx, rx = lab.roce[6, source] - frames[6, source], lab.roce[source, 6] - frames[source, 6]
        require(tx > 0 and rx > 0, f'{phase} did not bypass retained RAM via RXE')
        print(f'{phase}: exact direct read over RXE {rx}/{tx}', flush=True)
    lab.wait('reader return with pipe full', lambda: 6 not in lab.vm, 90, holders=(6,))
    require(lab.has(6, 'CUT-INVALID-RAM-PIPE-RETURNED') and
            grants('CUT-INVALID-RAM-AFTER') == [row for row in before if row not in reader],
            'did not return only the granted reader')
    with lab.vm[source].stdin as commands:
        commands.write(b'STOP-SOURCE\n')
    lab.wait('source return after reader bypass', lambda: source not in lab.vm, 90, holders=(source,))
    require(lab.has(source, 'cluster frame source: grant returned at committed index') and
            lab.has(source, 'CUT-SOURCE-DONE'), 'no committed source return')
    lab.spawn(7, 'after-idle-reader')
    lab.wait('distinct writer after reader and source returns', lambda: 7 not in lab.vm, 120, holders=(7,))
    check_successor(lab, 7, 'after-idle-reader', lab.opts.blocks)
    require(len(lab.boot_ids) == lab.opts.guests + 3, 'missing independent Linux boots')
    print('PASS: invalid host RAM policy bypassed with stderr full, exact returns and writer handoff', flush=True)


def run(opts, tmp, expiry_window):
    with ExitStack() as stack:
        lab = Lab(opts, tmp, stack)
        if opts.credential_preflight:
            for slot, mode in ((1, 'credential-check'), (1, 'credential-check-expired'),
                               (3, 'credential-check-local-expired')):
                if mode == 'credential-check-expired':
                    lab.guest_expiry_window = expiry_window
                lab.spawn(slot, mode)
                lab.wait(mode, lambda: slot not in lab.vm, 90, holders=(slot,))
                require(lab.has(slot, f'CUT-PREFLIGHT {mode}'), f'{mode} did not finish')
            print('PASS: offline preflight reports current and expired dates and rejects an expired local credential', flush=True)
            return
        if opts.seed_install_interrupt:
            lab.spawn(1, 'seed-interrupt')
            lab.wait('interrupted seed and refusal to reuse it', lambda: 1 not in lab.vm, 90, holders=(1,))
            require(lab.has(1, 'CUT-SEED-INTERRUPTED') and len(lab.boot_ids) == 1,
                    'no verified interruption and refusal through the installed CLI')
            if opts.seed_install_interrupt == 'stdout-full':
                require(lab.has(1, 'CUT-SEED-STDOUT-FULL'), 'no classified seed output failure')
            lab.spawn(1, 'seed-resume')
            lab.wait('verified resume of the same block member', lambda: 1 not in lab.vm, 90, holders=(1,))
            require(lab.has(1, 'CUT-SEED-RESUMED') and len(lab.boot_ids) == 2,
                    'did not resume and reopen the same seed member after reboot')
            print(f'PASS: seed resumed after the {opts.seed_install_interrupt} cut and reopened exactly', flush=True)
            return
        votes = (1, 2, 3)
        leader = lambda: next((s for s in votes if s in lab.vm and lab.has(s, 'confirmed a fresh majority')), None)
        for s in votes:
            lab.spawn(s, 'create')
        lab.wait('initial quorum', lambda: leader() and all(lab.has(s, 'holder service on') for s in votes), 90)
        require(all(lab.has(s, 'CUT-SEED-INSTALLED') for s in votes),
                'each voter must install and reopen its seed before enrollment')
        original_leader = leader()
        if opts.consensus_reissue and not opts.block_replace:
            recover_consensus_reissue(lab, expiry_window)
            return
        if opts.service_reissue:
            recover_service_reissue(lab, expiry_window)
            return
        if opts.live_consensus_expiry:
            live_consensus_expiry(lab, original_leader, expiry_window)
            return
        if opts.live_service_expiry or opts.live_consensus_leader_expiry:
            live_leader_expiry(lab, original_leader, expiry_window)
            return
        if opts.client_service_expiry:
            client_service_expiry(lab, expiry_window)
            return
        if opts.geometry_local:
            geometry_check(lab, votes, leader)
            return
        if opts.block_learner or opts.block_replace:
            block_learner(lab, votes, original_leader, expiry_window)
            return
        if opts.maintenance_hold:
            maintenance_hold(lab, votes, original_leader)
            return
        if opts.member_rebuild:
            member_rebuild(lab, votes, original_leader, expiry_window)
            return
        if opts.holder_retirement:
            holder_retirement(lab, votes, original_leader)
            return
        if opts.source_route_expiry:
            source_route_expiry(lab, votes, leader, expiry_window)
            return
        if opts.holder_expiry or opts.operator_expiry or opts.consensus_expiry or opts.service_expiry:
            credential_expiry(lab, votes, leader, expiry_window)
            return
        if opts.roster_drift:
            roster_drift(lab, votes)
            return
        if opts.linux_zeroout:
            linux_zeroout(lab, votes, leader)
            return
        if opts.writer_host_refusal or opts.late_writer_host_refusal:
            writer_host_refusal(lab, leader)
            return
        if opts.writer_machine_cut:
            writer_machine_cut(lab, votes, leader, expiry_window)
            return
        if opts.minority_write:
            minority_write(lab, votes, leader, original_leader)
            return
        if opts.cancel_writer_ticket:
            cancel_writer_ticket(lab, votes, original_leader, expiry_window)
            return
        if opts.writer_handoff or opts.planned_recall:
            writer_handoff(lab, original_leader)
            return
        if opts.return_recovery or opts.return_renewal or opts.return_reissue:
            return_recovery(lab, original_leader, expiry_window)
            return
        writer_mode = 'write-leader-cut' if opts.writer_leader_cut else 'write'
        lab.spawn(4, writer_mode)
        if opts.writer_leader_cut:
            lab.wait('flushed direct guard',
                     lambda: lab.has(4, 'CUT-WRITER-LEADER-ARM') and lab.write_calls, 90)
            guard = lab.write_calls.copy()
            require(len(guard) == 1 and next(iter(guard))[0] == original_leader,
                    'no single guard write to the voter about to be cut')
            lab.take_down(original_leader, cut=True)
            lab.wait('fresh writer majority after voter kernel kill', lambda: leader() is not None, 90)
            new_leader = leader()
            print(f'HOST: writer voter {original_leader} killed; voter {new_leader} ready', flush=True)
            lab.vm[4].stdin.write(b'IO-AFTER-WRITER-LEADER\n')
            lab.vm[4].stdin.flush()
        lab.wait('old writer', lambda: 4 not in lab.vm, 1200, holders=(4,))
        if opts.writer_leader_cut:
            require(lab.has(4, 'CUT-WRITER-LEADER-READ-EXACT') and lab.has(4, 'CUT-WRITER-LEADER-DIRECT-DONE') and
                    [s for s, _ in lab.write_calls - guard] == [new_leader],
                    'the direct writer did not read and submit exactly one new write after the cut')
        else:
            require(lab.has(4, f'CUT-EXACT write {opts.blocks} '), 'no usable initial write evidence')
        require(lab.has(4, f'CUT-EXACT read {opts.blocks} ') and lab.has(4, f'CUT-HOLDER-DONE {writer_mode}'),
                'no exact writer readback and committed return')
        if opts.mixed_zero_head or opts.mixed_zero_tail:
            require(lab.has(4, 'CUT-MIXED-BLOCK-WRITTEN'), 'mixed block not written and verified')
        if opts.source_state_missing:
            source_state_missing(lab, votes, leader)
            return
        if opts.source_client_only:
            source_client_only(lab, leader)
            return
        if opts.write_route_cut:
            require(set(lab.interrupted_write_routes) == set(votes) and
                    len(lab.write_calls) == 2 and len(lab.write_flows) == 2,
                    'did not interrupt one complete write route pass before exact retry')
            print('HOST: all first write routes interrupted; same attachment wrote and read both blocks', flush=True)
        if opts.return_cut:
            require({s for s, _ in lab.return_cut} == set(votes) and lab.dropped_returns[leader()],
                    'the switch did not lose the old writer’s committed return reply')
            print('Dropped writer return payload packets:', dict(lab.dropped_returns), flush=True)
        if opts.write_cut:
            require(lab.write_cut and lab.write_cut[0] == original_leader and lab.dropped_writes and lab.receipt_calls,
                    'no leader write reply loss and receipt lookup observed')
            require(len(lab.write_flows) == len(lab.write_calls) == 2,
                    'the original holder retried submission instead of settling from the receipt')
            if opts.write_leader_cut:
                survivors = set(votes) - {original_leader}
                require(set(lab.vm) == survivors and any(s in survivors for s, _ in lab.receipt_calls),
                        'no receipt lookup on a surviving voter after the leader kernel cut')
                lab.wait('fresh majority of surviving voters',
                         lambda: any(lab.has(s, 'confirmed a fresh majority') for s in survivors), 90)
            print(f'Lost second write reply: {lab.dropped_writes} payload packets; '
                  f'{len(lab.write_calls)} write submissions, {len(lab.receipt_calls)} receipt queries', flush=True)
        if opts.reader_return_reissue or opts.source_return_reissue:
            # Keep the other two disks serving while the source restarts
            # once to start its RDMA reader with a fresh enrollment.
            source = SOURCE_SLOT
            lab.take_down(source, cut=True)
            lab.wait('majority before reader reissue source', lambda: leader() is not None, 90)
            elected = leader()
            lab.spawn(source, 'source')
            lab.wait('source grant before reader recovery fault',
                     lambda: lab.has(source, 'cluster frame source: grant '), 90)
            if opts.source_return_reissue:
                source_return_reissue(lab, source, elected, expiry_window)
            else:
                reader_return_reissue(lab, source, elected, expiry_window)
            return
        first = 1 if opts.rxe_root else leader()
        for s in votes:
            if s in lab.vm:
                lab.take_down(s, cut=True)
        print('HOST: all three voter kernels cut', flush=True)
        for s in votes:
            lab.lines[s] = []
        lab.spawn(first, 'reopen')
        lab.wait('lone listener', lambda: lab.has(first, 'holder service on'), 120)
        lab.lone_probe = first
        lab.spawn(5, 'probe')
        lab.wait('lone holder refusal', lambda: 5 not in lab.vm, 90, holders=(5,))
        lab.lone_probe = None
        require(lab.has(5, 'CUT-LONE-REFUSED') and not leader() and lab.lone_acquire_fin and
                lab.traffic[first, 5], 'no completed acquisition send and refusal at the lone voter')
        source = SOURCE_SLOT
        if opts.source_port_busy:
            lab.spawn(source, 'reopen-source-port-busy')
            lab.wait('source voter reopens and restores a two-voter quorum',
                     lambda: lab.has(source, 'holder service on') and leader(), 90, holders=(source,))
            require(lab.has(source, 'CUT-REQUIRED-VOTER-PORTS-REFUSED') and
                    lab.has(source, 'CUT-SOURCE-PORT-OCCUPIED') and
                    lab.has(source, 'frame source disabled: bind: Address already in use') and
                    not lab.has(source, 'cluster frame source: grant '), 'unexpected listener or source outcome')
            lab.spawn(6, 'write-after-recovery')
            lab.wait('successor I/O requires the reopened voter', lambda: 6 not in lab.vm, 120, holders=(6,))
            check_successor(lab, 6, 'write-after-recovery', opts.blocks)
            require(set(lab.vm) == {first, source} and len(lab.boot_ids) == 8 and
                    not lab.has(source, 'cluster frame source: grant ') and not lab.roce,
                    'did not use exactly two voters or unexpectedly started a frame source')
            print('PASS: occupied frame port did not stop voter reopen; exact writer I/O and return through quorum',
                  flush=True)
            return
        if opts.same_dataset_peer_ram:
            lab.spawn(source, 'reopen')
            lab.wait('majority before paired sources', lambda: leader() is not None, 90)
            lab.spawn(SECOND_SOURCE, 'source')
            lab.wait('second source grant',
                     lambda: lab.has(SECOND_SOURCE, 'cluster frame source: grant '), 60)
            lab.take_down(source, cut=True)
            lab.spawn(source, 'source')
        elif opts.rxe_root and not (opts.idle_reader_return or opts.reader_host_refusal):
            # Start the source only after a non-source majority exists. A
            # failed startup attempt does not authorize a new grant attempt.
            other = next(s for s in votes if s not in (first, source))
            lab.spawn(other, 'reopen')
            lab.wait('majority before source startup', lambda: leader() is not None, 90)
            elected = leader()
            lab.spawn(source, 'source')
        else:
            for s in votes:
                if s != first:
                    lab.spawn(s, 'reopen')
        lab.wait('recovered quorum', lambda: leader() and all(
            lab.has(s, 'holder service on') for s in votes if not (opts.source_pipe_full and s == source)), 120)
        if opts.reader_source_name:
            lab.wait('source grant before the reader name check',
                     lambda: lab.has(source, 'cluster frame source: grant '), 60)
            before = lab.traffic.copy()
            lab.spawn(6, 'read-source-name', source)
            lab.wait('device exposure or refusal before reader admission',
                     lambda: lab.has(6, 'CUT-READER-SOURCE-NAME-DEVICE') or
                             lab.has(6, 'CUT-READER-SOURCE-NAME-REFUSED'), 90, holders=(6,))
            require(not lab.has(6, 'CUT-READER-SOURCE-NAME-DEVICE'),
                    'incorrect source name exposed a ublk device')
            require(not any(lab.traffic[s, 6] > before[s, 6] or lab.traffic[6, s] > before[6, s]
                            for s in votes) and not lab.roce,
                    'name refusal reached quorum or frame transport')
            with lab.vm[6].stdin as commands:
                commands.write(b'RETRY-SOURCE-NAME\n')
            lab.wait('exact read with corrected source name and same holder state',
                     lambda: 6 not in lab.vm, 120, holders=(6,))
            require(lab.has(6, 'CUT-READER-SOURCE-NAME-RECOVERED') and
                    lab.roce[source, 6] > 0 and lab.roce[6, source] > 0,
                    'corrected reader did not verify both blocks and return')
            print('PASS: source-name mismatch refused before a reader grant; corrected reader exact over RXE', flush=True)
            return
        if opts.reader_host_refusal:
            lab.spawn(6, 'read-host-refusal', source)
            lab.wait('unsuitable reader host refusal', lambda: 6 not in lab.vm, 90, holders=(6,))
            require(lab.has(6, 'CUT-READER-HOST-REFUSED') and
                    not any(lab.traffic[s, 6] or lab.traffic[6, s] for s in votes) and
                    not any(lab.roce.values()), 'host refusal reached quorum or frame transport')
            lab.spawn(7, 'after-idle-reader')
            lab.wait('distinct writer after reader host refusal', lambda: 7 not in lab.vm, 120, holders=(7,))
            check_successor(lab, 7, 'after-idle-reader', opts.blocks)
            require(len(lab.boot_ids) == opts.guests + 3, 'missing independent Linux boots')
            print('PASS: no socket, reader grant traffic, device, or RAM reservation; distinct writer exact', flush=True)
            return
        if opts.idle_reader_return or opts.reader_start_stop or opts.late_reader_host_refusal:
            if opts.reader_start_stop or opts.late_reader_host_refusal:
                lab.wait('source grant before reader startup',
                         lambda: lab.has(source, 'cluster frame source: grant '), 60)
                lab.cut_attach_pair = True
                mode = 'read-late-host-refusal' if opts.late_reader_host_refusal else 'read-start-stop'
                lab.spawn(6, mode, source)
                lab.wait('reader checking its source after acquisition',
                         lambda: lab.attach_pair_slot is not None, 60, holders=(6,))
                commands = lab.vm[6].stdin
                commands.write(b'MASK-CONTROL\n' if opts.late_reader_host_refusal else b'STOP-READER\n')
                commands.flush()
                marker = 'CUT-READER-CONTROL-MASKED' if opts.late_reader_host_refusal else 'CUT-READER-SIGNAL'
                lab.wait(marker, lambda: lab.has(6, marker), 60, holders=(6,))
                lab.cut_attach_pair = False
            else:
                lab.spawn(6, 'read-idle-pipe' if opts.idle_reader_pipe_full else 'read-idle-return', source)
            lab.wait('unused reader RAM and committed return', lambda: 6 not in lab.vm, 90, holders=(6,))
            if opts.idle_reader_pipe_full:
                require(not lab.has(6, 'CUT-IDLE-READER-PIPE-BLOCKED'),
                        'a full stderr pipe retained the unused reader grant')
                require(lab.has(6, 'CUT-IDLE-READER-PIPE-RETURNED'),
                        'did not confirm the unused reader return with stderr full')
            require(lab.has(6, 'CUT-IDLE-READER-RETURNED') and
                    (opts.idle_reader_pipe_full or lab.has(6, 'CUT-READER-CACHE-DRAINED')) and
                    any(lab.traffic[s, 6] for s in votes) and not any(lab.roce.values()),
                    'no exact idle return with reachable voters and no frame delivery')
            if opts.late_reader_host_refusal:
                def confirmed_grants(marker):
                    prefix = marker + ' '
                    [line] = [row for row in lab.lines[6] if row.startswith(prefix)]
                    report = json.loads(line.removeprefix(prefix))
                    require(report['status'] == 'confirmed' and report['source'] == 'quorum',
                            'expected a quorum-confirmed grant view')
                    return report['grants']

                before = confirmed_grants('CUT-LATE-CONTROL-BEFORE')
                after = confirmed_grants('CUT-LATE-CONTROL-AFTER')
                reader = [row for row in before if row['holder'] == READERS[1]]
                require(len(reader) == 1 and reader[0]['mode'] == 'read' and
                        after == [row for row in before if row not in reader],
                        'late refusal did not return only the unused reader grant')
            if opts.reader_start_stop or opts.late_reader_host_refusal:
                with lab.vm[source].stdin as commands:
                    commands.write(b'STOP-SOURCE\n')
                lab.wait('source committed return', lambda: source not in lab.vm, 90, holders=(source,))
                require(lab.has(source, 'cluster frame source: grant returned at committed index') and
                        lab.has(source, 'CUT-SOURCE-DONE'), 'no committed source return')
            lab.spawn(7, 'after-idle-reader')
            lab.wait('distinct writer after unused reader return', lambda: 7 not in lab.vm, 120, holders=(7,))
            check_successor(lab, 7, 'after-idle-reader', opts.blocks)
            require(len(lab.boot_ids) == opts.guests + 3, 'missing independent Linux boots')
            reason = ('reader refused at the late host check' if opts.late_reader_host_refusal else
                      'reader stopped during source check' if opts.reader_start_stop else 'no source grant')
            print(f'PASS: {reason}, no reader device or RXE payload; host slot free and distinct writer exact', flush=True)
            return
        if opts.rxe_root:
            ready = 'CUT-SOURCE-PIPE-GRANTED' if opts.source_pipe_full else 'cluster frame source: grant '
            lab.wait('source grant', lambda: lab.has(source, ready), 60, holders=(source,))
        if opts.invalid_ram_pipe:
            invalid_ram_pipe(lab, source)
            return
        mode = 'read'
        if opts.rxe_mapped_gid == 'missing':
            mode = 'read-missing-gid'
        elif opts.rxe_source_kill:
            mode = 'read-source-kill'
        elif opts.rxe_cut:
            mode = 'read-cut'
        elif opts.leader_cut:
            mode = 'read-leader-cut'
        elif opts.minority_read:
            mode = 'read-minority'
        elif opts.warm_minority_read:
            mode = 'read-warm-minority'
        elif opts.same_dataset_peer_ram:
            mode = 'read-same-dataset-ram'
        elif opts.failed_drain:
            mode = 'read-drain'
        elif opts.issue_cut:
            mode = 'read-issue-cut'
        elif opts.handoff:
            mode = 'read-handoff'
        elif opts.fragment_control_cut:
            mode = 'read-fragment-cut'
        elif opts.fragment_recall:
            mode = 'read-fragment-recall'
        elif opts.source_return:
            mode = 'read-source-return'
        elif opts.hold_source_recall:
            mode = 'read-held-recall'
        elif opts.source_connect_cut:
            mode = 'read-connect-cut'
        elif opts.source_reply_cut or opts.sink_ready_cut or opts.source_pair_cut:
            mode = 'read-ready-pipe' if opts.sink_ready_pipe_full else 'read-reply-cut'
        lab.spawn(6, mode, source if opts.rxe_root else 0)
        if opts.rxe_mapped_gid == 'missing':
            lab.wait('missing GID refused and sink returned', lambda: 6 not in lab.vm, 90, holders=(6,))
            require(lab.has(6, 'CUT-MISSING-GID-RETURNED') and not lab.roce and not lab.frame_connects,
                    'the wrong GID started peer traffic or retained the sink grant')
            with lab.vm[source].stdin as commands:
                commands.write(b'STOP-SOURCE\n')
            lab.wait('source return after missing GID', lambda: source not in lab.vm, 90, holders=(source,))
            require(lab.has(source, 'cluster frame source: grant returned at committed index') and
                    lab.has(source, 'CUT-SOURCE-DONE') and len(lab.boot_ids) == opts.guests + 3,
                    'no committed source return on independent boots')
            print('PASS: missing local GID returned EIO without peer traffic and both grants returned', flush=True)
            return
        if opts.hold_source_recall:
            read_during_source_recall(lab, source)
            return
        if opts.same_dataset_peer_ram:
            same_dataset_peer_ram(lab, source)
            return
        if opts.source_return:
            if opts.zero_blocks:
                lab.wait('cold populated guard before zero batch', lambda: lab.has(6, 'CUT-ZERO-ARM'), 60)
                before, controls, connects = lab.roce.copy(), lab.traffic.copy(), lab.frame_connects
                require(before[source, 6] and before[6, source] and connects, 'no populated RXE guard')
                commands = lab.vm[6].stdin
                commands.write(b'READ-ZERO\n')
                commands.flush()
                lab.wait('eight exact direct zero blocks', lambda: lab.has(6, 'CUT-ZERO-NS'), 90)
                samples = next(line for line in lab.lines[6] if line.startswith('CUT-ZERO-NS ')).split()[1:]
                require(len(samples) == 8 and all(int(n) > 0 for n in samples), 'invalid zero-read samples')
                forward, reverse = (lab.roce[source, 6] - before[source, 6],
                                    lab.roce[6, source] - before[6, source])
                opened = lab.frame_connects - connects
                if opts.zero_blocks == 'local':
                    require(lab.roce == before and not opened, 'zero synthesis opened a peer connection')
                else:
                    require(forward > 0 and reverse > 0 and opened >= 16, 'control did not fetch both zero fragments')
                require(any(lab.traffic[s, 6] > controls[s, 6] for s in votes), 'no voter response to zero batch')
                print(f'ZERO-BATCH {opts.zero_blocks}: RXE {forward}/{reverse}, opens {opened}, ns {samples}', flush=True)
            mixed = opts.mixed_zero_head or opts.mixed_zero_tail
            if mixed:
                lab.wait('cold mixed block read armed', lambda: lab.has(6, 'CUT-MIXED-BLOCK-ARM'), 30)
                before, controls, connects = lab.roce.copy(), lab.traffic.copy(), lab.frame_connects
                lab.vm[6].stdin.write(b'READ-MIXED-BLOCK\n')
                lab.vm[6].stdin.flush()
                lab.wait('exact cold mixed block bytes', lambda: lab.has(6, 'CUT-MIXED-BLOCK-EXACT'), 30)
                forward = lab.roce[source, 6] - before[source, 6]
                reverse = lab.roce[6, source] - before[6, source]
                opened = lab.frame_connects - connects
                require(forward > 0 and reverse > 0 and opened == (1 if mixed == 'local' else 2),
                        f'unexpected mixed block receives: RXE {forward}/{reverse}, opens {opened}')
                require(any(lab.traffic[s, 6] > controls[s, 6] for s in votes), 'no voter response to mixed block read')
                layout = 'HEAD' if opts.mixed_zero_head else 'TAIL'
                print(f'MIXED-{layout} {mixed}: RXE {forward}/{reverse}, opens {opened}', flush=True)
            if opts.pair_refill:
                repeat = int(opts.pair_refill == 'fifo-control')
                for step, want in enumerate((1, repeat), 1):
                    before, controls, connects = lab.roce.copy(), lab.traffic.copy(), lab.frame_connects
                    command = lab.vm[6].stdin
                    command.write(b'READ-PAIR\n')
                    command.flush()
                    marker = f'CUT-PAIR-EXACT {step}'
                    lab.wait(marker, lambda: lab.has(6, marker), 30, holders=(6,))
                    opened = lab.frame_connects - connects
                    require(opened == want and (lab.roce != before) == bool(want),
                            f'{marker}: expected {want} peer opens, got {opened}')
                    require(any(lab.traffic[s, 6] > controls[s, 6] for s in votes),
                            f'{marker}: no fresh voter response')
                    print(f'{marker}: {opened} peer opens and fresh voter traffic', flush=True)
            lab.wait('exact warm guard on the direct reader', lambda: lab.has(6, 'CUT-SOURCE-RETURN-ARM'), 60)
            before = lab.roce.copy()
            require(before[source, 6] and before[6, source], 'the warm guard did not use cross-kernel RXE')
            with lab.vm[source].stdin as commands:
                commands.write(b'STOP-SOURCE\n')
            lab.wait('source return before the cold miss', lambda: source not in lab.vm, 90, holders=(source,))
            require(lab.has(source, 'cluster frame source: grant returned at committed index') and
                    lab.has(source, 'CUT-SOURCE-DONE'), 'no committed source return')
            connects = lab.frame_connects
            require(connects, 'no frame connection during warmup')
            with lab.vm[6].stdin as commands:
                commands.write(b'READ-AFTER-RETURN\n')
            lab.wait('two cold refusals and exact warm data on the original direct reader',
                     lambda: lab.has(6, 'CUT-SOURCE-RETURN-EXACT'), 30)
            require(lab.roce == before and lab.frame_connects == connects,
                    'the reader used the retired peer after a checked absence')
        if opts.fragment_control_cut:
            lab.wait('cold reader before its first read', lambda: lab.has(6, 'CUT-FRAGMENT-ARM'), 60)
            lab.fragment_demands.clear()
            lab.fragment_before = lab.roce[source, 6]
            lab.fragment_cut = True
            commands = lab.vm[6].stdin
            commands.write(b'READ-WITH-PAIR-CUT\n')
            commands.flush()
            try:
                lab.wait('EIO between two fragments without reader retirement',
                         lambda: lab.has(6, 'CUT-FRAGMENT-REFUSED'), 20, holders=(6,))
            finally:
                print('Dropped second fragment pair flows:', sorted(lab.fragment_pairs_dropped),
                      'first frame demands:', sorted(lab.fragment_demands), flush=True)
            require(len(lab.fragment_demands) == 1 and {s for s, _ in lab.fragment_pairs_dropped} == set(votes),
                    'did not deliver the first fragment and block all second pair routes')
            lab.fragment_cut = False
            lab.fragment_demands.clear()
            commands.write(b'READ-WITH-PAIR-RESTORED\n')
            commands.flush()
            lab.wait('exact cold read on the same attachment', lambda: lab.has(6, 'CUT-FRAGMENT-RECOVERED'), 30)
            require(len(lab.fragment_demands) == 2, 'the refused read published a partial cache fill')
            commands.write(b'VERIFY-READER\n')
            commands.flush()
        if opts.source_connect_cut:
            lab.wait('exact warm guard on the direct reader', lambda: lab.has(6, 'CUT-CONNECT-ARM'), 60)
            before = lab.roce.copy()
            require(before[source, 6] and before[6, source], 'guard did not use cross-kernel RXE')
            commands = lab.vm[6].stdin
            commands.write(b'REFUSE-CONNECT\n')
            commands.flush()
            lab.wait('two cold refusals and exact warm guard', lambda: lab.has(6, 'CUT-CONNECT-REFUSED'), 20)
            require(lab.roce == before, 'a connect refusal forwarded RoCEv2')
            commands.write(b'RESTORE-CONNECT\n')
            commands.flush()
            lab.wait('exact cold read on the original direct descriptor', lambda: lab.has(6, 'CUT-CONNECT-EXACT'), 30)
            require(lab.roce[source, 6] > before[source, 6] and lab.roce[6, source] > before[6, source],
                    'the recovered cold block did not use cross-kernel RXE')
        if opts.leader_cut:
            if opts.attach_leader_cut:
                lab.wait('first source-pair check before creating the Linux device',
                         lambda: lab.attach_pair_slot is not None, 60, holders=(6,))
                require(lab.attach_pair_slot == elected and not lab.roce and
                        not lab.has(6, 'CUT-LEADER-ARM'),
                        'the granting voter was not reached before Linux attachment')
            else:
                lab.wait('exact guard on the live direct reader', lambda: lab.has(6, 'CUT-LEADER-ARM'), 60)
                require(lab.roce[source, 6] and lab.roce[6, source],
                        'the original reader did not fetch its guard over RXE')
            require({s for s in votes if lab.has(s, 'confirmed a fresh majority')} == {elected},
                    'a second voter reported leadership before the cut')
            with lab.vm[6].stdin as commands:
                before = lab.roce.copy()
                if opts.fragment_leader_cut:
                    lab.fragment_demands.clear()
                    lab.fragment_before = before[source, 6]
                    lab.fragment_cut = True
                    commands.write(b'READ-COLD\n')
                    commands.flush()
                    lab.wait('second pair lookup after the first fragment',
                             lambda: lab.fragment_pairs_dropped, 20, holders=(6,))
                    require(len(lab.fragment_demands) == 1 and
                            {voter for voter, _ in lab.fragment_pairs_dropped} == {elected} and
                            not lab.has(6, 'CUT-LEADER-COLD-EXACT'),
                            'no elected-voter pair lookup between the two cold fragments')
                    # A survivor can answer before its log reaches the switch.
                    # Snapshot the first fragment at the cut, not at that log.
                    before = lab.roce.copy()
                lab.take_down(elected, cut=True)
                print(f'HOST: elected voter {elected} kernel cut; source {source} remains live', flush=True)
                survivors = set(votes) - {elected}
                lab.fragment_cut = False
                lab.wait('fresh majority after leader cut',
                         lambda: any(lab.has(s, 'confirmed a fresh majority') for s in survivors), 90)
                if opts.attach_leader_cut:
                    lab.wait('first exact direct read after attachment through a survivor',
                             lambda: lab.has(6, 'CUT-LEADER-ARM'), 60, holders=(6,))
                    require(lab.roce[source, 6] and lab.roce[6, source],
                            'no RXE after the pre-attachment leader cut')
                    before = lab.roce.copy()
                if not opts.fragment_leader_cut:
                    commands.write(b'READ-COLD\n')
                    commands.flush()
                lab.wait('exact cold block on the original Linux descriptor',
                         lambda: lab.has(6, 'CUT-LEADER-COLD-EXACT'), 30, holders=(6,))
                require(lab.roce[source, 6] > before[source, 6] and lab.roce[6, source] > before[6, source],
                        'no cross-kernel RoCEv2 delivered after elected voter loss')
                if opts.fragment_leader_cut:
                    require(len(lab.fragment_demands) == 2, 'expected exactly two demands for the one cold read')
                    print('One cold read: two peer demands, elected voter stopped between fragments', flush=True)
                before = lab.roce.copy()
                commands.write(b'READ-WARM\n')
                commands.flush()
                lab.wait('exact warm block on the original Linux descriptor',
                         lambda: lab.has(6, 'CUT-LEADER-WARM-EXACT'), 30, holders=(6,))
                require(lab.roce == before, 'warm block sent RoCEv2 payload')
                commands.write(b'READ-HOLE\n')
                commands.flush()
                lab.wait('exact hole on the original Linux descriptor',
                         lambda: lab.has(6, 'CUT-LEADER-HOLE-EXACT'), 30, holders=(6,))
                commands.write(b'VERIFY-LEADER-RECOVERY\n')
        if opts.warm_minority_read:
            if opts.read_window_order:
                lab.wait('warm read window armed', lambda: lab.has(6, 'CUT-WINDOW-ARM '), 90)
                [limit] = [line.split()[1] for line in lab.lines[6] if line.startswith('CUT-WINDOW-ARM ')]
                order = ('wide', 'split') if opts.read_window_order == 'wide-first' else ('split', 'wide')
                for kind in order:
                    start = len(lab.lines[6])
                    rx, control = lab.roce.copy(), lab.traffic.copy()
                    lab.vm[6].stdin.write(f'WINDOW-{kind}\n'.encode())
                    lab.vm[6].stdin.flush()
                    marker = f'CUT-WINDOW-DONE {kind} '
                    lab.wait(marker, lambda: lab.has(6, marker), 90, holders=(6,))
                    [done] = [line for line in lab.lines[6][start:] if line.startswith(marker)]
                    [elapsed] = [int(line.split()[2]) for line in lab.lines[6][start:]
                                 if line.startswith(f'CUT-WINDOW-NS {kind} ')]
                    ios, sectors = map(int, done.split()[2:])
                    tx = sum(lab.traffic[6, s] - control[6, s] for s in votes)
                    replies = sum(lab.traffic[s, 6] - control[s, 6] for s in votes)
                    require(sectors == 256 and ios > 0 and tx > 0 and replies > 0 and lab.roce == rx,
                            f'{kind}: expected exact warm direct read and voter traffic without peer payload')
                    print(f'READ-WINDOW {kind} max_kib={limit} ios={ios} sectors={sectors} '
                          f'voter_tx={tx} voter_rx={replies} elapsed_ns={elapsed}', flush=True)
            lab.wait('exact cold sweep', lambda: lab.has(6, 'CUT-CACHE-PRIMED'), 90)
            bound_fuse = opts.reader_host_ram in ('fuse-bound-policy', 'fuse-bound-runtime')
            peer_pressure = opts.reader_host_ram in ('peer-last', 'peer-full')
            bypass = bound_fuse or opts.reader_host_ram in ('full', 'peer-full', 'fuse-first', 'bind-slot')
            if peer_pressure:
                require(lab.has(6, f'CUT-HOST-PEER-PRESSURE {opts.reader_host_ram}') and
                        lab.has(6, f'CUT-EXACT direct-sweep {opts.blocks}'),
                        'missing kernel cell pressure or exact direct ublk reads')
            if opts.reader_host_ram != 'none':
                outcome = ('not_configured' if opts.reader_host_ram == 'initialize-guard'
                           else 'bypassed' if bypass else 'reserved')
                require(lab.has(6, f'CUT-HOST-RAM {outcome}'), 'missing exact host RAM disposition')
                if opts.reader_host_ram.startswith('fuse-'):
                    fuse = ('reserved' if bound_fuse or opts.reader_host_ram == 'fuse-first'
                            else 'bypassed')
                    require(lab.has(6, f'CUT-HOST-FUSE-EXACT {fuse}') and
                            lab.has(6, f'CUT-EXACT direct-sweep {opts.blocks}'),
                            'missing exact live FUSE or direct ublk read')
            require(lab.roce[source, 6] and lab.roce[6, source], 'cold sweep did not fetch payload over RXE')
            before, controls = lab.roce.copy(), lab.traffic.copy()
            commands = lab.vm[6].stdin
            if opts.peer_resident_bytes:
                require(lab.has(6, 'CUT-EXACT direct-sweep 32') and lab.frame_connects == 32,
                        'each cold block must fetch its single nonzero frame')
                oldest = int(opts.peer_resident_bytes == 'bounded')
                for command, marker, demands in (
                    (b'PROBE-CACHE\n', 'CUT-CACHE-LAST', 0),
                    (b'READ-FIRST\n', 'CUT-CACHE-FIRST', oldest),
                    (b'READ-LAST\n', 'CUT-CACHE-REFILLED', 0),
                ):
                    rx, control, connects = lab.roce.copy(), lab.traffic.copy(), lab.frame_connects
                    commands.write(command)
                    commands.flush()
                    lab.wait(marker, lambda: lab.has(6, marker), 90)
                    require(lab.frame_connects - connects == demands and
                            (lab.roce != rx) == bool(demands), f'{marker}: incorrect peer refill traffic')
                    require(any(lab.traffic[s, 6] > control[s, 6] for s in votes),
                            f'{marker}: missing voter response')
                    print(f'{marker}: {demands} actual peer demands and fresh voter traffic', flush=True)
            elif opts.reader_cache_frames is None:
                commands.write(b'READ-WARM\n')
                commands.flush()
                lab.wait('same blocks on the same live reader', lambda: lab.has(6, 'CUT-CACHE-WARM'), 90)
                require(lab.roce == before, 'warm sweep sent RoCEv2 packets')
            elif opts.reader_cache_frames == 1:
                for probe in range(1, 4):
                    marker = f'CUT-CACHE-ONE-FRAME {probe}'
                    lab.fragment_demands.clear()
                    rx, control = lab.roce.copy(), lab.traffic.copy()
                    commands.write(b'PROBE-ONE-FRAME\n')
                    commands.flush()
                    lab.wait(marker, lambda: lab.has(6, marker), 90)
                    require(len(lab.fragment_demands) == 1 and lab.roce[source, 6] > rx[source, 6],
                            f'{marker}: expected one actual peer demand, got {len(lab.fragment_demands)}')
                    require(any(lab.traffic[s, 6] > control[s, 6] for s in votes),
                            f'{marker}: missing voter response')
                    print(f'{marker}: one peer demand and fresh voter traffic', flush=True)
            else:
                for command, marker, hit in (
                    (b'PROBE-CACHE\n', 'CUT-CACHE-LAST', opts.reader_cache_frames == 2 and not bypass),
                    (b'READ-FIRST\n', 'CUT-CACHE-FIRST', False),
                    (b'READ-LAST\n', 'CUT-CACHE-REFILLED', False),
                ):
                    rx, control = lab.roce.copy(), lab.traffic.copy()
                    commands.write(command)
                    commands.flush()
                    lab.wait(marker, lambda: lab.has(6, marker), 90)
                    fwd = lab.roce[source, 6] - rx[source, 6]
                    rev = lab.roce[6, source] - rx[6, source]
                    require(lab.roce == rx if hit else (fwd > 0 and rev > 0),
                            f'{marker}: unexpected RXE traffic {fwd}/{rev}')
                    require(sum(lab.traffic[s, 6] - control[s, 6] for s in votes) > 0,
                            f'{marker}: missing voter response')
                    print(f'{marker}: {fwd} forward, {rev} reverse RoCEv2 datagrams', flush=True)
            require(sum(lab.traffic[6, s] - controls[6, s] for s in votes) > 0 and
                    sum(lab.traffic[s, 6] - controls[s, 6] for s in votes) > 0,
                    'warm sweep did not contact the voters')
            for line in lab.lines[6]:
                if 'CUT-EXACT read-sweep ' in line:
                    print(line, flush=True)
            print('Observed cold RoCEv2 datagrams:', dict(before), flush=True)
            if opts.reader_host_ram == 'initialize-guard':
                rx, control = lab.roce.copy(), lab.traffic.copy()
                commands.write(b'CHECK-RAM-INITIALIZATION\n')
                commands.flush()
                marker = 'CUT-RAM-INITIALIZATION-REFUSED'
                lab.wait(marker, lambda: lab.has(6, marker), 90, holders=(6,))
                require(lab.roce == rx and any(lab.traffic[s, 6] > control[s, 6] for s in votes),
                        'unconfigured reader did not serve a warm read with fresh voter traffic after refusal')
                print(f'{marker}: exact same-device read, zero RXE payload, fresh voter traffic', flush=True)
            if peer_pressure or opts.reader_host_ram == 'initialize-guard':
                with commands:
                    commands.write(b'FINISH-PEER-RAM\n')
                lab.wait('peer reader clean return', lambda: 6 not in lab.vm, 120, holders=(6,))
                marker = ('CUT-RAM-INITIALIZED-AFTER-RETURN' if opts.reader_host_ram == 'initialize-guard'
                          else 'CUT-HOST-PEER-READER-RETURNED')
                require(lab.has(6, 'CUT-READER-CACHE-DRAINED') and lab.has(6, marker),
                        'missing cache drain, policy or cell check, or reader return')
                with lab.vm[source].stdin as stop:
                    stop.write(b'STOP-SOURCE\n')
                lab.wait('source return after peer RAM test', lambda: source not in lab.vm, 90, holders=(source,))
                require(lab.has(source, 'CUT-SOURCE-DONE') and
                        lab.has(source, 'cluster frame source: grant returned at committed index'),
                        'missing committed source return')
                require(len(lab.boot_ids) == opts.guests + 3, 'missing independent Linux boots')
                print(f'PASS: host RAM {opts.reader_host_ram} exact Linux ublk reads and committed returns', flush=True)
                return
            if opts.reader_host_ram == 'fuse-reader-loss':
                with commands:
                    commands.write(b'KILL-MIXED-READER\n')
                lab.wait('FUSE recovered the dead reader host RAM slot',
                         lambda: 6 not in lab.vm, 120, holders=(6,))
                require(lab.has(6, 'CUT-HOST-READER-KILLED') and lab.has(6, 'CUT-HOST-FUSE-REOPENED'),
                        'missing abrupt reader loss or FUSE reuse')

                def grants(slot):
                    marker = 'CUT-CACHE-GRANTS '
                    observations = [json.loads(line[len(marker):]) for line in lab.lines[slot]
                                    if line.startswith(marker)]
                    require(len(observations) == 1 and observations[0]['status'] == 'confirmed' and
                            observations[0]['source'] == 'quorum', f'no exact quorum view from guest {slot}')
                    return observations[0]['grants']

                lost = [row for row in grants(6) if row['holder'] == READERS[1]]
                require(len(lost) == 1 and lost[0]['mode'] == 'read' and not lost[0]['recall_requested'],
                        f'expected the live cached read grant, got {lost}')
                with lab.vm[source].stdin as stop:
                    stop.write(b'STOP-SOURCE\n')
                lab.wait('frame source committed return', lambda: source not in lab.vm, 90, holders=(source,))
                require(lab.has(source, 'CUT-SOURCE-DONE') and
                        lab.has(source, 'cluster frame source: grant returned at committed index'),
                        'missing committed source return')
                lab.spawn(7, 'probe-lost-reader')
                lab.wait('distinct writer refused by lost read grant alone',
                         lambda: 7 not in lab.vm, 90, holders=(7,))
                require(lab.has(7, 'CUT-LOST-READER-BLOCKS-WRITER') and grants(7) == lost,
                        'quorum did not retain exactly the lost reader grant')
                require(len(lab.boot_ids) == opts.guests + 3, 'missing independent Linux boots')
                print('PASS: FUSE reused node RAM after SIGKILL; the exact lost block grant still excludes a writer',
                      flush=True)
                return
            if opts.reader_host_ram in ('fuse-first', 'fuse-second'):
                if opts.reader_host_ram == 'fuse-first':
                    before, controls = lab.roce.copy(), lab.traffic.copy()
                    commands.write(b'RELEASE-FUSE\n')
                    commands.flush()
                    lab.wait('bypassed reader after FUSE export', lambda: lab.has(6, 'CUT-HOST-BYPASS-STAYS'), 90)
                    require(lab.roce[source, 6] > before[source, 6] and lab.roce[6, source] > before[6, source]
                            and any(lab.traffic[s, 6] > controls[s, 6] for s in votes),
                            'live bypassed reader changed cache behavior after FUSE export')
                with commands:
                    commands.write(b'FINISH-MIXED\n')
                lab.wait('clean mixed carrier shutdown', lambda: 6 not in lab.vm, 120, holders=(6,))
                require(lab.has(6, 'CUT-HOST-READER-RETURNED') and lab.has(6, 'CUT-HOST-FUSE-REOPENED'),
                        'missing committed sink return or exact final FUSE reopen')
                require(lab.has(6, 'CUT-READER-CACHE-DRAINED'), 'missing cache drain before sink return')
                with lab.vm[source].stdin as stop:
                    stop.write(b'STOP-SOURCE\n')
                lab.wait('source return after mixed carrier test', lambda: source not in lab.vm, 90, holders=(source,))
                require(lab.has(source, 'CUT-SOURCE-DONE') and
                        lab.has(source, 'cluster frame source: grant returned at committed index'),
                        'missing committed source return')
                require(len(lab.boot_ids) == opts.guests + 3, 'missing independent Linux boots')
                print(f'PASS: host RAM {opts.reader_host_ram} shared by live FUSE and RXE block carriers', flush=True)
                return
        if opts.read_probe_cut:
            elected = leader()
            lab.read_probe_leader = elected
            before = lab.roce.copy()
            commands.write(b'READ-AFTER-PROBE-CUT\n')
            commands.flush()
            try:
                lab.wait('exact warm read after interrupted voter confirmation',
                         lambda: lab.has(6, 'CUT-READ-PROBE-RECOVERED'), 30)
            finally:
                print('Dropped peer response packets:', dict(lab.dropped_probe_replies),
                      'holder read flows:', sorted(lab.read_probe_calls), flush=True)
            require(set(lab.dropped_probe_replies) == set(votes) - {elected} and
                    all(len(lab.read_probe_flows[s]) == opts.read_probe_streams for s in votes if s != elected) and
                    len(lab.read_probe_calls) == 1 and next(iter(lab.read_probe_calls))[0] == elected and
                    lab.roce == before and
                    {s for s in votes if lab.has(s, 'confirmed a fresh majority')} == {elected},
                    'did not recover on the same leader after dropping both peers without a payload or another holder call')
            lab.read_probe_leader = None
        if opts.reader_control_cut:
            before, controls = lab.roce.copy(), lab.traffic.copy()
            lab.cut_reader_control = True
            commands.write(b'READ-WITHOUT-CONTROL\n')
            commands.flush()
            lab.wait('EIO without retiring the reader', lambda: lab.has(6, 'CUT-CONTROL-REFUSED'), 30)
            require(lab.roce == before and all(lab.dropped_reader_control[6, s] > 0 for s in votes),
                    'did not cut all reader holder routes before a peer receive')
            lab.cut_reader_control = False
            commands.write(b'READ-WITH-CONTROL\n')
            commands.flush()
            lab.wait('exact read on the same attachment after restoring control',
                     lambda: lab.has(6, 'CUT-CONTROL-RECOVERED'), 30)
            require(lab.roce == before and lab.has(6, f'CUT-EXACT read-one {opts.blocks}') and
                    sum(lab.traffic[s, 6] - controls[s, 6] for s in votes) > 0 and
                    not lab.has(6, 'reader grant returned'), 'no fresh witness on the same warm attachment')
        if opts.minority_read:
            lab.wait('exact warm guard on the direct reader', lambda: lab.has(6, 'CUT-MINORITY-ARM'), 60)
            before, controls, connects = lab.roce.copy(), lab.traffic.copy(), lab.frame_connects
            require(before[source, 6] and before[6, source] and connects, 'no warm guard over RXE')
            if opts.first_rx_route_cut:
                require(lab.has(6, 'CUT-RXE-ROUTE-WITHHELD') and lab.has(6, 'CUT-RXE-ROUTE-RESTORED'),
                        'first cold read did not encounter the withheld IPv6 route')
            peers = [s for s in votes if s != source]
            require(not lab.has(source, 'confirmed a fresh majority'), 'source logged readiness before the cut')
            for s in peers:
                lab.take_down(s, cut=True)
            require(set(lab.vm) == {source, 6}, 'test did not leave exactly one voter')
            commands = lab.vm[6].stdin
            commands.write(b'READ-IN-MINORITY\n')
            commands.flush()
            lab.wait('cold and warm unchanged refusals in minority',
                     lambda: lab.has(6, 'CUT-MINORITY-DIRECT-REFUSED'), 60)
            require(lab.roce == before and lab.frame_connects == connects and
                    lab.traffic[6, source] > controls[6, source] and
                    lab.traffic[source, 6] > controls[source, 6], 'no live minority refusal before peer I/O')
            require(not lab.has(source, 'grant returned at committed index'), 'lone source committed return')
            split = opts.source_raft_split
            if split:
                lab.split_raft_source = source
            try:
                for s in peers:
                    lab.spawn(s, 'reopen-minority')
                lab.wait('fresh majority and reopened holder listeners', lambda: leader() and
                         all(lab.has(s, 'holder service on') for s in peers), 90)
                if opts.warm_witness_route_cut:
                    lab.wait('source leads the recovered majority', lambda: lab.has(source, 'confirmed a fresh majority'), 90)
                    lab.cut_warm_witness = True
                if split:
                    require(leader() in peers, 'no non-source voter reported a fresh majority')
                    print(f'SOURCE-RAFT WARM BEGIN {time.monotonic_ns()} source={source}', flush=True)
                commands.write(b'READ-AFTER-MAJORITY\n')
                commands.flush()
                lab.wait('warm data and hole on the original direct reader',
                         lambda: lab.has(6, 'CUT-MINORITY-WARM-EXACT'), 60)
                if opts.warm_witness_route_cut:
                    require(lab.warm_witness_flow is not None, 'no first warm witness connection was cut')
                    lab.cut_warm_witness = False
                require(lab.roce == before and lab.frame_connects == connects,
                        'the restored warm read fetched payload')
                dropped_before_cold = lab.source_raft_drops
                if split:
                    require(dropped_before_cold and not lab.has(source, 'confirmed a fresh majority'),
                            'no observed source Raft cut through the warm read')
                    if split == 'until-warm':
                        lab.split_raft_source = None
                    print(f'SOURCE-RAFT COLD BEGIN {time.monotonic_ns()} cut={split} '
                          f'dropped={dropped_before_cold}', flush=True)
                try:
                    with commands:
                        commands.write(b'READ-COLD-AGAIN\n')
                    lab.wait('exact restored cold read on the original direct reader',
                             lambda: lab.has(6, 'CUT-MINORITY-COLD-EXACT'), 60)
                    require(lab.roce[source, 6] > before[source, 6] and lab.roce[6, source] > before[6, source],
                            'the restored cold block did not use cross-kernel RXE')
                finally:
                    if split:
                        dropped = lab.source_raft_drops - dropped_before_cold
                        exact = lab.has(6, 'CUT-MINORITY-COLD-EXACT')
                        print(f'SOURCE-RAFT COLD END {time.monotonic_ns()} dropped={dropped} exact={exact}', flush=True)
                if split == 'until-cold':
                    require(dropped > 0 and not lab.has(source, 'confirmed a fresh majority'),
                            'no observed source Raft cut during the cold read')
            finally:
                lab.split_raft_source = None
        if opts.warm_minority_read:
            for s in votes:
                if s != source:
                    lab.take_down(s, cut=True)
            print(f'HOST: both non-source voter kernels cut; source {source} alone', flush=True)
            require(set(lab.vm) == {source, 6}, 'test did not leave exactly one voter')
            before, controls = lab.roce.copy(), lab.traffic.copy()
            commands = lab.vm[6].stdin
            commands.write(b'READ-IN-MINORITY\n')
            commands.flush()
            lab.wait('exact block refused with one voter',
                     lambda: lab.has(6, f'CUT-MINORITY-REFUSED {opts.blocks}'), 30)
            if bound_fuse:
                require(lab.has(6, 'CUT-HOST-POLICY-RESTORED'),
                        'missing original FUSE reservation and release checks')
            require(lab.roce == before and
                    lab.traffic[6, source] > controls[6, source] and
                    lab.traffic[source, 6] > controls[source, 6], 'no live minority refusal with an idle RDMA path')
            require(not lab.has(source, 'grant returned at committed index'), 'lone source committed return')
            with commands:
                commands.write(b'STOP-READER\n')
            lab.wait('minority reader guest poweroff', lambda: 6 not in lab.vm, 30, holders=(6,))
        elif opts.fragment_recall:
            lab.spawn(7, 'handoff-fragment')
            lab.wait('warm guard and writer guest armed', lambda: lab.has(6, 'CUT-FAULT-ARM') and
                     lab.has(7, 'CUT-FRAGMENT-WRITER-ARM'), 90)
            before = lab.roce.copy()
            require(before[source, 6] and before[6, source], 'no warm guard over RXE')
            lab.fragment_demands.clear()
            lab.fragment_before = before[source, 6]
            lab.fragment_cut = True
            commands = lab.vm[6].stdin
            commands.write(b'READ-COLD\n')
            commands.flush()
            lab.wait('second pair lookup reached after the first cold RXE fragment',
                     lambda: lab.fragment_pairs_dropped, 20)
            require(len(lab.fragment_demands) == 1, 'not exactly one cold peer demand before recall')
            with lab.vm[7].stdin as commands_writer:
                commands_writer.write(b'QUEUE-WRITER\n')
            lab.wait('local recall closes admission while the read is held',
                     lambda: lab.has(6, 'CUT-FRAGMENT-RECALL') and lab.has(7, 'CUT-FRAGMENT-WRITER-QUEUED'), 8)
            require(not lab.has(6, 'CUT-COLD-REFUSED'), 'read refused before quorum recall')
            lab.fragment_cut = False
            lab.wait('unchanged direct refusal and retained Linux opener',
                     lambda: lab.has(6, 'CUT-FRAGMENT-OPENER-HELD'), 20)
            require(lab.has(6, 'CUT-COLD-REFUSED') and len(lab.fragment_demands) == 1 and
                    not lab.has(6, 'CUT-SINK-DONE') and not lab.successor_write_calls,
                    'partial fill or premature handoff while the opener was live')
            with commands:
                commands.write(b'CLOSE-OPENER\n')
            lab.wait('recalled sink and source commit return', lambda: 6 not in lab.vm and
                     lab.has(source, 'cluster frame source: grant returned at committed index'), 90, holders=(6, 7))
            require(lab.has(6, 'CUT-SINK-DONE'), 'no drain and committed return of the sink')
            lab.wait('successor write and return', lambda: 7 not in lab.vm, 120, holders=(7,))
            check_successor(lab, 7, 'handoff-fragment', opts.blocks)
        elif opts.source_pair_cut:
            lab.wait('exact warm guard before cutting source pair checks', lambda: lab.has(6, 'CUT-FAULT-ARM'), 60)
            before = lab.roce.copy()
            require(before[source, 6] and before[6, source], 'no verified warm guard over RXE')
            # The source can also dial its local holder service without going
            # through the switch. Withhold its Raft path so that service cannot
            # substitute a local row for a confirmed pair. The other voters
            # still serve the reader and can commit its return.
            lab.split_raft_source = source
            lab.frame_fault = 'pair'
            with lab.vm[6].stdin as commands:
                commands.write(b'READ-COLD\n')
            lab.wait('direct read refusal and reader return', lambda: 6 not in lab.vm, 45, holders=(6,))
            require(lab.has(6, 'CUT-COLD-REFUSED') and lab.has(6, 'CUT-SINK-DONE') and
                    lab.cut_source_pair_flows and lab.source_raft_drops and lab.roce == before,
                    'source pair fault did not refuse the cold read without RXE and return the reader grant')
            require(lab.frame_sessions & lab.frame_selectors & lab.frame_routes and not lab.frame_ready,
                    'the pinned reader did not complete TLS and send its selection and route before refusal')
            lab.wait('source reports an unconfirmed pair before SEND',
                     lambda: lab.has(source, 'read pair not confirmed before SEND:'), 20,
                     holders=(source,))
            require(not lab.has(source, 'grant returned at committed index'), 'source returned before stop')
            lab.frame_fault = lab.split_raft_source = None
            with lab.vm[source].stdin as commands:
                commands.write(b'STOP-SOURCE\n')
            lab.wait('source returns after the pair fault', lambda: source not in lab.vm, 60, holders=(source,))
            require(lab.has(source, 'grant returned at committed index') and lab.has(source, 'CUT-SOURCE-DONE'),
                    'source did not return after the fault was removed')
        elif opts.source_reply_cut or opts.sink_ready_cut:
            lab.wait('exact direct warm guard before cutting peer control', lambda: lab.has(6, 'CUT-FAULT-ARM'), 60)
            before = lab.roce.copy()
            require(before[source, 6] and before[6, source], 'no verified warm guard over RXE')
            if opts.sink_ready_pipe_full:
                commands = lab.vm[6].stdin
                commands.write(b'FILL-STDERR\n')
                commands.flush()
                lab.wait('reader stderr filled before the READY cut', lambda: lab.has(6, 'CUT-READY-PIPE-FULL'),
                         15, holders=(6,))
            lab.frame_fault = 'ready' if opts.sink_ready_cut else 'reply'
            with lab.vm[6].stdin as commands:
                commands.write(b'READ-COLD\n')
            lab.wait('direct read refusal and sink return after missing peer control', lambda: 6 not in lab.vm, 60,
                     holders=(6,))
            require(lab.has(6, 'CUT-COLD-REFUSED') and lab.has(6, 'CUT-SINK-DONE') and
                    len(lab.frame_sessions) == 1 and lab.frame_sessions == lab.frame_routes and
                    lab.dropped_frame_control and lab.roce == before,
                    f'expected one established demand and no further RXE: sessions={lab.frame_sessions}, '
                    f'route calls={lab.frame_routes}, dropped packets={lab.dropped_frame_control}')
            if opts.sink_ready_pipe_full:
                before_grants = reissue_grants(lab, 6, 'CUT-READY-PIPE-BEFORE')
                after_grants = reissue_grants(lab, 6, 'CUT-READY-PIPE-AFTER')
                reader, = [g for g in before_grants if g['holder'] == READERS[1] and g['mode'] == 'read']
                require(lab.frame_ready == lab.frame_sessions, 'READY was not sent after posting the receive')
                if lab.has(6, 'CUT-READY-PIPE-BLOCKED'):
                    require(reader in after_grants and lab.has(6, 'receive discarded: Flushed') and
                            lab.has(6, 'CUT-READY-PIPE-RELEASED'), 'pipe stall was not isolated to receive discard')
                    raise RuntimeError('a full stderr pipe retained the sink grant at receive discard')
                require(after_grants == [g for g in before_grants if g != reader],
                        'sink did not return only its own grant with stderr full')
            elif opts.sink_ready_cut:
                require(lab.frame_ready == lab.frame_sessions and lab.has(6, 'receive discarded: Flushed'),
                        'no sent READY and matching flushed receive')
                lines = lab.lines[6]
                flushed = next(i for i, line in enumerate(lines) if 'receive discarded: Flushed' in line)
                returned = next(i for i, line in enumerate(lines) if 'reader grant returned at committed index' in line)
                require(flushed < returned, 'reader returned before discarding the posted receive')
            else:
                require(not lab.frame_ready and not lab.has(6, 'receive discarded:'), 'reply cut reached receive post')
            lab.wait('source reports no SEND submitted',
                     lambda: lab.has(source, 'cluster frame demand refused: frame refused before SEND:'), 20)
            require(not lab.has(source, 'grant returned at committed index'), 'source returned before recall')
            lab.frame_fault = None
            lab.spawn(7, 'handoff')
            lab.wait('source return after writer recall', lambda: lab.has(source, 'grant returned at committed index'),
                     90, holders=(7,))
            lab.wait('successor write and return', lambda: 7 not in lab.vm, 120, holders=(7,))
            require(lab.has(7, 'queued writer ticket'), 'no queued writer ticket')
            check_successor(lab, 7, 'handoff', opts.blocks)
        elif opts.rxe_cut:
            lab.wait('cold read armed', lambda: lab.has(6, 'CUT-FAULT-ARM'), 60)
            before = lab.roce.copy()
            lab.cut_rxe = True
            commands = lab.vm[6].stdin
            commands.write(b'READ-COLD\n')
            commands.flush()
            if opts.rxe_source_kill:
                lab.wait('first blocked SEND during the direct cold read',
                         lambda: lab.dropped_rxe[source, 6] > 0, 15)
                require(not lab.has(6, 'CUT-COLD-REFUSED'), 'read refused before the source was killed')
                lab.take_down(source, cut=True)
                print(f'HOST: source kernel {source} killed after its first blocked RoCE packet', flush=True)
            lab.wait('cold read refusal and sink return', lambda: lab.has(6, 'CUT-SINK-DONE'), 30)
            require(lab.has(6, 'CUT-COLD-REFUSED') and lab.roce == before and
                    lab.dropped_rxe[source, 6] > 0, 'did not refuse a posted SEND across the cut')
            if not opts.rxe_source_kill:
                lab.wait('source reports unsettled SEND', lambda: lab.has(source, 'grant retained'), 15)
            require(not lab.has(source, 'grant returned at committed index'), 'source returned an unsettled SEND')
            with commands:
                commands.write(b'TRY-WRITER\n')
            lab.wait('competing writer refusal', lambda: 6 not in lab.vm, 30, holders=(6,))
            require(lab.has(6, 'CUT-WRITER-BUSY') and
                    not lab.has(source, 'grant returned at committed index'), 'unsettled source must exclude writer')
            if opts.withdraw:
                lab.spawn(7, 'withdraw')
                lab.wait('queued writer withdrawal', lambda: 7 not in lab.vm, 40, holders=(7,))
                require(lab.has(7, 'CUT-WRITER-WITHDRAWN') and
                        not lab.has(source, 'grant returned at committed index'), 'withdrawal must not release the source')
        elif opts.failed_drain:
            lab.wait('exact cold read and retained opener', lambda: lab.has(6, 'CUT-DRAIN-ARM'), 900)
            require(lab.has(6, f'CUT-EXACT read {opts.blocks} ') and
                    lab.roce[source, 6] and lab.roce[6, source], 'no exact cold RXE read before failed drain')
            lab.spawn(7, 'drain-waiter')
            if opts.recall_cache:
                marker = f'CUT-RECALL-CELL-{opts.recall_cache.upper()}'
                lab.wait('node RAM disposition with the recalled Linux opener held',
                         lambda: lab.has(6, marker), 25, holders=(6, 7))
                require(not lab.has(6, 'CUT-DRAIN-REFUSED') and not lab.successor_write_calls,
                        'cache probe followed device failure or writer attachment')
            lab.wait('source return and explicit failed drain', lambda: lab.has(6, 'CUT-DRAIN-REFUSED') and
                     lab.has(source, 'cluster frame source: grant returned at committed index'), 60)
            require(lab.vm[7].poll() is None, 'writer not waiting when reader drain failed')
            lab.wait('writer withdrawal after failed reader drain', lambda: 7 not in lab.vm, 40, holders=(7,))
            require(lab.has(7, 'CUT-WRITER-WITHDRAWN'), 'writer did not withdraw without attachment')
            with lab.vm[6].stdin as commands:
                commands.write(b'CLOSE-OPENER\n')
            lab.wait('reader test guest poweroff', lambda: 6 not in lab.vm, 30, holders=(6,))
            with lab.vm[source].stdin as commands:
                commands.write(b'STOP-SOURCE\n')
            lab.wait('source clean stop', lambda: source not in lab.vm, 30, holders=(source,))
            require(lab.has(source, 'CUT-SOURCE-DONE'), 'no clean source stop')
        elif opts.issue_cut:
            lab.wait('cold reader holding an opener', lambda: lab.has(6, 'CUT-HANDOFF-READY'), 900)
            require(lab.has(6, f'CUT-EXACT read {opts.blocks} ') and
                    lab.roce[source, 6] and lab.roce[6, source], 'no exact cold RXE read')
            lab.spawn(7, 'issue-cut')
            lab.wait('writer queue ticket', lambda: lab.has(7, 'CUT-ISSUE-WAITER'), 30)
            # Keep all retry requests away from the voters until both readers
            # have returned. Then let a request through, but lose its reply.
            lab.issue_cut = 'pause'
            with lab.vm[6].stdin as commands:
                commands.write(b'CLOSE-OPENER\n')
            lab.wait('separate drained returns', lambda: 6 not in lab.vm and
                     lab.has(source, 'cluster frame source: grant returned at committed index'), 25, holders=(6,))
            require(lab.has(6, 'CUT-SINK-DONE'), 'no drained sink return')
            lab.issue_cut = leader()
            lab.wait('lost the leader’s writer reply after both returns', lambda: bool(lab.dropped_issues), 15)
            # Keep suppressing retransmits on the original connection, but
            # never mask the reply on the new withdrawal connection.
            lab.issue_cut = None
            with lab.vm[7].stdin as commands:
                commands.write(b'STOP-WAITER\n')
            lab.wait('unused issued grant returned without a device', lambda: 7 not in lab.vm, 25, holders=(7,))
            require(lab.has(7, 'CUT-ISSUE-RETURNED') and
                    lab.has(7, 'previously issued unused grant'), 'loss did not follow committed issuance')
            print('Dropped writer service reply packets:', dict(lab.dropped_issues), flush=True)
            lab.spawn(8, 'after-issue-cut')
            if opts.successor_read_probe_cut:
                target = 2049 + max(0, opts.blocks - 2)
                lab.wait('successor with a live direct descriptor before the selected read',
                         lambda: lab.has(8, f'CUT-SUCCESSOR-READ-ARM {target}'), 60, holders=(8,))
                elected = leader()
                lab.read_probe_origin = (8, b'tidefs-writer-read/1')
                lab.read_probe_leader = elected
                before = lab.roce.copy()
                with lab.vm[8].stdin as commands:
                    commands.write(b'READ-AFTER-PROBE-CUT\n')
                    commands.flush()
                    try:
                        lab.wait('exact direct successor read after interrupted voter confirmation',
                                 lambda: lab.has(8, f'CUT-SUCCESSOR-READ-RECOVERED {target}'),
                                 30, holders=(8,))
                    finally:
                        print('Dropped successor peer response packets:', dict(lab.dropped_probe_replies),
                              'holder read flows:', sorted(lab.read_probe_calls), flush=True)
                    require(set(lab.dropped_probe_replies) == set(votes) - {elected} and
                            all(len(lab.read_probe_flows[s]) == opts.read_probe_streams for s in votes if s != elected) and
                            len(lab.read_probe_calls) == 1 and next(iter(lab.read_probe_calls))[0] == elected and
                            lab.roce == before and not lab.successor_write_calls,
                            'successor did not read through the elected voter before its first write')
                    lab.read_probe_leader = None
                    commands.write(b'VERIFY-SUCCESSOR\n')
            lab.wait('distinct successor write and return', lambda: 8 not in lab.vm, 120, holders=(8,))
            check_successor(lab, 8, 'after-issue-cut', opts.blocks)
        elif opts.source_return:
            lab.spawn(7, 'handoff')
            lab.wait('drained sink return after source retirement', lambda: 6 not in lab.vm, 90, holders=(6, 7))
            require(lab.has(6, 'CUT-SINK-DONE'), 'missing drained sink return')
            lab.wait('successor write and return', lambda: 7 not in lab.vm, 120, holders=(7,))
            require(lab.has(7, 'queued writer ticket'), 'no queued writer ticket')
            check_successor(lab, 7, 'handoff', opts.blocks)
        elif opts.handoff or opts.minority_read:
            if opts.handoff:
                lab.wait('cold reader before writer request', lambda: lab.has(6, 'CUT-HANDOFF-READY'), 900)
                require(lab.has(6, f'CUT-EXACT read {opts.blocks} ') and
                        lab.roce[source, 6] and lab.roce[6, source], 'no exact cold RXE read')
            lab.spawn(7, 'handoff')
            lab.wait('recalled reader and source return', lambda: 6 not in lab.vm and
                     lab.has(source, 'cluster frame source: grant returned at committed index'), 90, holders=(6, 7))
            require(lab.has(6, 'CUT-SINK-DONE'), 'no drain and committed return of the sink')
            if opts.cache_return_check:
                require(lab.has(6, 'CUT-READER-CACHE-DRAINED'), 'missing cache drain before grant return')
            lab.wait('successor write and return', lambda: 7 not in lab.vm, 120, holders=(7,))
            require(lab.has(7, 'queued writer ticket'), 'no queued writer ticket')
            check_successor(lab, 7, 'handoff', opts.blocks)
        else:
            if opts.source_witness_leader_cut:
                lab.wait('source witness lookup after its live pair check',
                         lambda: lab.source_witness_cut is not None, 60, holders=(6,))
                lost = lab.source_witness_cut
                require(lost != source and lost == elected and not any(lab.roce.values()),
                        'witness cut did not target the elected voter before RXE')
                lab.take_down(lost, cut=True)
                print(f'HOST: cut voter {lost} on the source witness lookup before RXE', flush=True)
            lab.wait('successor', lambda: 6 not in lab.vm, 900, holders=(6,))
            if opts.measure_read:
                for phase, count in (('cold', opts.blocks), ('warm', 64)):
                    samples = [line for line in lab.lines[6] if re.fullmatch(
                        rf'CUT-READ-TIME {phase} {count} [1-9][0-9]* [1-9][0-9]*', line)]
                    require(len(samples) == 1, f'missing exact {phase} direct read measurement')
            else:
                require(lab.has(6, f'CUT-EXACT read {opts.blocks} '), 'no usable successor data')
            require(lab.has(6, f'CUT-HOLDER-DONE {mode}'), 'no usable successor return')
            if opts.rxe_root:
                require(lab.roce[source, 6] > 0 and lab.roce[6, source] > 0, 'no bidirectional cross-kernel RoCEv2')
                print('Observed cross-kernel RoCEv2 packets:', dict(lab.roce), flush=True)
                with lab.vm[source].stdin as commands:
                    commands.write(b'STOP-SOURCE\n')
                lab.wait('source return and clean stop', lambda: source not in lab.vm, 90, holders=(source,))
                returned = ('CUT-SOURCE-PIPE-RETURNED' if opts.source_pipe_full else
                            'cluster frame source: grant returned at committed index')
                require(lab.has(source, returned) and lab.has(source, 'CUT-SOURCE-DONE'),
                        'no committed source return')
        require(len(lab.boot_ids) == opts.guests + 3 + 2 * opts.minority_read,
                f'missing independent Linux boots: {lab.boot_ids}')
        if opts.reader_acquire_cut:
            require(set(lab.dropped_reader_acquire) == set(votes) and
                    any(len(lab.reader_acquire_flows[s]) > 2 for s in votes),
                    'the switch did not cut one complete acquisition pass before a retry')
            print('PASS: one reader attachment retried its acquisition after every first reply was lost:',
                  dict(lab.dropped_reader_acquire), flush=True)
        elif opts.attach_leader_cut:
            print('PASS: installed reader attached and returned through a survivor after losing its granting voter',
                  flush=True)
        elif opts.fragment_leader_cut:
            print('PASS: one direct Linux read completed across elected voter loss between its RXE fragments', flush=True)
        elif opts.leader_cut:
            print('PASS: live reader recovered exact cold RXE bytes after elected voter kernel loss', flush=True)
        elif opts.writer_leader_cut:
            print('PASS: same direct writer read and flushed after voter loss; both blocks recovered after restart',
                  flush=True)
        elif opts.minority_read:
            print('PASS: same direct reader refused warm and cold reads in minority, recovered and drained before handoff',
                  flush=True)
        elif opts.warm_minority_read:
            if opts.reader_host_ram != 'none':
                print(f'PASS: host RAM {opts.reader_host_ram} routed exact reads and refused in minority', flush=True)
            elif opts.reader_cache_frames is None:
                print('PASS: warm reader skipped RXE payload but still refused the same cached block in minority', flush=True)
            else:
                print(f'PASS: reader with {opts.reader_cache_frames} cache frames routed exact reads and refused in minority', flush=True)
        elif opts.failed_drain:
            print('PASS: retained Linux opener refused reader drain and forced writer withdrawal', flush=True)
        elif opts.issue_cut:
            print('PASS: previously issued grant returned after reply loss; distinct writer verified exact I/O', flush=True)
        elif opts.handoff:
            print('PASS: writer recalled both RXE readers and wrote after separate committed returns', flush=True)
        elif opts.source_return:
            print('PASS: retired source refused only cold I/O; sink drained and returned before writer takeover',
                  flush=True)
        elif opts.fragment_recall:
            print('PASS: quorum recall between RXE fragments refused unchanged direct I/O; opener drained before handoff',
                  flush=True)
        elif opts.sink_ready_cut:
            print('PASS: sink posted a receive, lost READY, refused the read and flushed before return; successor wrote',
                  flush=True)
        elif opts.source_reply_cut:
            print('PASS: established peer reply lost before RXE; direct read refused, both grants returned, successor wrote',
                  flush=True)
        elif opts.source_pair_cut:
            print('PASS: pinned TLS completed without a confirmed source pair; no RXE; both grants returned',
                  flush=True)
        elif opts.source_connect_cut:
            print('PASS: refused source connections left the same Linux reader usable for warm and restored cold I/O',
                  flush=True)
        elif opts.rxe_source_kill:
            print('PASS: direct cold read refused without payload after source kernel loss; '
                  'sink returned and dead source still fenced the writer', flush=True)
        elif opts.rxe_cut:
            print('PASS: cold read refused, no RoCEv2 payload forwarded during cut, source retained, competing writer refused',
                  dict(lab.dropped_rxe), flush=True)
            if opts.withdraw:
                print('PASS: queued writer withdrew with no device; source remained pinned', flush=True)
        elif opts.rxe_mapped_gid:
            print('PASS: exact blocks after all three voters restarted, over the configured non-default RXE GIDs',
                  flush=True)
        else:
            print(f'PASS: {opts.blocks} exact blocks after all three voter machines restarted', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'kernel', 'busybox'):
        parser.add_argument(name, type=lambda s: Path(s).resolve())
    parser.add_argument('ublk', type=lambda s: s if s == 'builtin' else Path(s).resolve(),
                        help="matching ublk module or 'builtin' for BLK_DEV_UBLK=y")
    parser.add_argument('out', type=lambda s: Path(s).resolve())
    parser.add_argument('--blocks', type=int, default=1024, choices=range(1, 1025), metavar='1..1024')
    parser.add_argument('--member-mib', type=int, default=1536, metavar='96..2048',
                        help='capacity of each voter member (not the exported volume)')
    parser.add_argument('--geometry-local', action='store_true', help='check offline local resize and snapshot refusal and original quorum recovery')
    parser.add_argument('--linux-zeroout', action='store_true',
                        help='check Linux discard refusal and zeroout across a cold voter restart')
    parser.add_argument('--seed-install-interrupt', nargs='?', const='payload', choices=('payload', 'backup', 'receipt', 'stdout-full'),
                        help='interrupt seed installation or lose the completed report on full stdout')
    parser.add_argument('--rxe-root', type=Path, help='guest tree with RXE provider, userspace tools and any required modules')
    parser.add_argument('--rxe-driver', choices=['module', 'builtin'], default='module',
                        help='load matching RXE modules (default), or use RXE built into the supplied kernel')
    parser.add_argument('--measure-read', action='store_true',
                        help='time exact cold and primed direct 4 KiB reads on the recovered RXE reader')
    parser.add_argument('--source-pipe-full', action='store_true',
                        help='keep frame-source voter stderr full through the first read and grant return')
    parser.add_argument('--rxe-mapped-gid', nargs='?', const='present', choices=('present', 'missing'),
                        help='select a non-default IPv4-mapped GID (missing: refuse at the sink)')
    parser.add_argument('--source-port-busy', action='store_true',
                        help='occupy the frame port while reopening the second voter needed for quorum')
    parser.add_argument('--source-state-missing', action='store_true',
                        help='hide the source state on reboot while retaining its committed grant')
    parser.add_argument('--source-client-only', action='store_true',
                        help='refuse a frame source enrolled with a client-only certificate')
    parser.add_argument('--source-pair-cut', action='store_true',
                        help='withhold only the frame source’s live pair check during an authenticated cold read')
    parser.add_argument('--rxe-cut', action='store_true', help='drop only RoCEv2 during the recovery guest’s cold read')
    parser.add_argument('--source-witness-leader-cut', action='store_true',
                        help='cut the elected voter on the first frame source witness after a full restart')
    parser.add_argument('--withdraw', action='store_true', help='also time out a queued writer after the RXE cut')
    parser.add_argument('--leader-cut', action='store_true', help='kill the elected voter between two reads on one RXE device')
    parser.add_argument('--reader-acquire-cut', action='store_true',
                        help='lose the original reader acquisition reply on each voter once')
    parser.add_argument('--attach-leader-cut', action='store_true',
                        help='with --leader-cut, stop the granting voter before the reader device is created')
    parser.add_argument('--fragment-leader-cut', action='store_true',
                        help='with --leader-cut, stop the elected voter between fragments of the same cold read')
    parser.add_argument('--rxe-source-kill', action='store_true',
                        help='with --rxe-cut, kill the source kernel at its first blocked SEND')
    parser.add_argument('--minority-read', action='store_true', help='cut both non-source voters before a cold read on the live RXE device')
    parser.add_argument('--warm-witness-route-cut', action='store_true',
                        help='interrupt the first witness connection to the leader after minority recovery')
    parser.add_argument('--source-raft-split', choices=('until-warm', 'until-cold'),
                        help='restore the source voter Raft link after the first warm or cold recovery read')
    parser.add_argument('--volume-status-stdout-full', action='store_true',
                        help='check confirmed and unknown reservation reports with /dev/full during --minority-write')
    parser.add_argument('--minority-writer-trace-pipe', action='store_true',
                        help='fill the writer stderr before the minority Linux read')
    parser.add_argument('--minority-write', action='store_true', help='isolate two live voters before a direct write on the live ublk device')
    parser.add_argument('--writer-leader-cut', action='store_true', help='kill the elected voter between flushed writes on one open direct Linux descriptor')
    parser.add_argument('--warm-minority-read', action='store_true', help='measure exact cold and warm sweeps, then retry a cached block in minority')
    parser.add_argument('--reader-cache-frames', type=int, choices=[0, 1, 2],
                        help='probe exact reads with a zero-, one-, or two-frame cache')
    parser.add_argument('--read-window-order', choices=['wide-first', 'split-first'],
                        help='compare one direct 128 KiB syscall with 32 direct 4 KiB syscalls')
    parser.add_argument('--peer-resident-bytes', choices=['bounded', 'payload-control'],
                        help='probe 32 long frames competing for one 128 KiB node RAM cell')
    parser.add_argument('--pair-refill', choices=['preserve', 'fifo-control'],
                        help='check a two-frame refill after a one-fragment mixed-block read')
    parser.add_argument('--reader-host-ram',
                        choices=['none', 'free', 'full', 'initialize-guard', 'peer-last', 'peer-full', 'fuse-first', 'fuse-second', 'fuse-bound-policy',
                                 'fuse-bound-runtime', 'fuse-reader-loss', 'bind-slot'],
                        default='none',
                        help='probe a host slot, optionally with a collocated ordinary FUSE owner')
    parser.add_argument('--write-cut', action='store_true', help='lose the second 4 KiB write reply and recover its exact receipt')
    parser.add_argument('--write-route-cut', action='store_true',
                        help='interrupt each voter once before the second write can submit')
    parser.add_argument('--write-leader-cut', action='store_true', help='also kill the voter when it first tries to send the withheld reply')
    parser.add_argument('--return-stdout-full', action='store_true',
                        help='send the first confirmed recovery receipt to /dev/full; requires --return-recovery')
    parser.add_argument('--return-cut', action='store_true', help='drop all three initial replies to the drained writer’s return')
    parser.add_argument('--return-recovery', action='store_true',
                        help='lose the return ACK, cut the writer kernel and replay from its original state disk')
    parser.add_argument('--return-renewal', action='store_true',
                        help='withhold a drained return, elect a different voter and recover from the original holder disk')
    parser.add_argument('--return-reissue', action='store_true',
                        help='recover an exact saved drain after writer certificate expiry and minority refusal')
    parser.add_argument('--source-return-reissue', action='store_true',
                        help='recover a drained frame source after expiry and voter election')
    parser.add_argument('--reader-return-reissue', action='store_true',
                        help='recover a drained ublk reader after expiry and voter election')
    parser.add_argument('--planned-recall-stdout-full', action='store_true',
                        help='send the first confirmed recall receipt to /dev/full; requires --planned-recall')
    parser.add_argument('--planned-recall', action='store_true',
                        help='request an exact writer recall with the CLI before a successor queues')
    parser.add_argument('--roster-drift', action='store_true',
                        help='refuse altered holder role and service incarnation on an enrolled voter')
    parser.add_argument('--retire-stdout-full', action='store_true',
                        help='send the first retirement receipt to /dev/full; requires --holder-retirement')
    parser.add_argument('--holder-retirement', action='store_true',
                        help='retire a drained holder, restart all voters and reject the retired identity')
    parser.add_argument('--holder-expiry', action='store_true',
                        help='restart all voters with an unused holder expired and verify exact successor I/O')
    parser.add_argument('--source-route-expiry', choices=('source', 'sink'),
                        help='reopen a voter with an expired optional frame source or sink certificate')
    parser.add_argument('--operator-expiry', action='store_true',
                        help='recover a sealed maintenance hold with a same-key operator reissue after expiry')
    parser.add_argument('--consensus-expiry', action='store_true',
                        help='recover with the original majority after the third consensus certificate expires')
    parser.add_argument('--live-consensus-expiry', action='store_true',
                        help='expire a consensus credential without restarting the pair holding a live TLS stream')
    parser.add_argument('--live-consensus-leader-expiry', action='store_true',
                        help="expire the active block leader's consensus certificate without stopping any voter")
    parser.add_argument('--live-service-expiry', action='store_true',
                        help="expire the active block leader's holder service without restarting its peers")
    parser.add_argument('--client-service-expiry', action='store_true',
                        help='expire one voter service certificate only on a fresh holder clock')
    parser.add_argument('--consensus-reissue', action='store_true',
                        help='renew original consensus leaves after expiry, optionally in the replacement scenario')
    parser.add_argument('--service-reissue', action='store_true',
                        help='restart an original voter with a same-key service reissue, then serve exact ublk data')
    parser.add_argument('--service-expiry', action='store_true',
                        help='recover with the original majority after the third holder-service certificate expires')
    parser.add_argument('--credential-stdout-full', action='store_true',
                        help='lose the bundle receipts, then enroll using those exact credentials')
    parser.add_argument('--deployment-stdout-full', action='store_true',
                        help='lose the provisioning path receipt and start the cluster from the reported bundle')
    parser.add_argument('--credential-preflight', action='store_true',
                        help='check certificate dates and expiry refusal without starting any voter')
    parser.add_argument('--learner-stdout-full', action='store_true',
                        help='send admission and readiness responses to /dev/full; requires --block-learner')
    parser.add_argument('--block-learner', action='store_true',
                        help='admit and confirm the exact nonvoting learner across minority and full restart')
    parser.add_argument('--replace-stdout-full', action='store_true',
                        help='send the first final replacement receipt to /dev/full; requires plain --block-replace')
    parser.add_argument('--block-replace', action='store_true',
                        help='replace one held voter, then exercise old and successor majorities')
    parser.add_argument('--lagging-original', action='store_true',
                        help='finish replacement without original slot 1, then elect slot 4 with slot 1')
    parser.add_argument('--lagging-replacement', action='store_true',
                        help='finish replacement without slot 4, then recover with it and one original')
    parser.add_argument('--replacement-expiry', action='store_true',
                        help='replay the exact completed replacement after its service certificate expires')
    parser.add_argument('--check-promoted-service', action='store_true',
                        help='require the promoted voter to reopen with exactly its committed holder service')
    parser.add_argument('--check-promoted-consensus', action='store_true',
                        help='require the promoted voter to reopen with exactly its committed consensus route')
    parser.add_argument('--promoted-consensus-reissue', action='store_true',
                        help='with --block-replace --saved-successor-route, renew the final promoted consensus leaf after expiry')
    parser.add_argument('--promoted-service-reissue', action='store_true',
                        help='with --block-replace --saved-successor-route, renew the final promoted service after expiry')
    parser.add_argument('--saved-successor-route', action='store_true',
                        help='with --block-replace, reconnect using a saved route when original holder services are unreachable')
    parser.add_argument('--live-block-promotion', action='store_true',
                        help='with --block-replace, cut the old leader and require the running learner to lead without restart')
    parser.add_argument('--replacement-reader', action='store_true',
                        help='with --block-replace, check an RXE reader after promotion')
    parser.add_argument('--rebuild-promoted-member', action='store_true',
                        help='with --block-replace, interrupt and resume a member rebuild on the promoted voter')
    parser.add_argument('--maintenance-stdout-full', action='store_true',
                        help='send confirmed enter, status and resume output to /dev/full; requires --maintenance-hold')
    parser.add_argument('--maintenance-hold', action='store_true',
                        help='hold block acquisition under the sealed operator key across voter restart')
    parser.add_argument('--rebuild-after-expiry', action='store_true',
                        help='rebuild after the original leaves expire, then use same-key reissues for live quorum')
    parser.add_argument('--rebuild-stdout-full', action='store_true',
                        help='lose the completed rebuild receipt, then confirm the same offline replay')
    parser.add_argument('--member-rebuild', action='store_true',
                        help='cut and resume offline rebuild of the original voter on a blank replacement member')
    parser.add_argument('--issue-cut', action='store_true', help='drop the queued writer reply after both RXE grants return')
    parser.add_argument('--reader-control-cut', action='store_true', help='also restore reader-to-voter control on the same warm attachment')
    parser.add_argument('--read-probe-cut', action='store_true', help='interrupt voter confirmation during a warm ublk read')
    parser.add_argument('--successor-read-probe-cut', action='store_true',
                        help='interrupt voter confirmation on a selected direct successor writer read')
    parser.add_argument('--read-probe-streams', type=int, choices=[1, 2], default=1,
                        help='number of response streams to withhold from each follower in a read probe cut')
    parser.add_argument('--source-return', action='store_true',
                        help='return the source grant before a cold miss, then hand off the still-attached sink')
    parser.add_argument('--hold-source-recall', choices=('serial', 'independent'),
                        help='hold a source recall TLS hello while one cold Linux reader issues a demand')
    parser.add_argument('--zero-blocks', choices=('local', 'peer'),
                        help='with --source-return, compare exact cold zero blocks and a fresh zero read after source return')
    parser.add_argument('--mixed-zero-tail', choices=('local', 'peer'),
                        help='with --zero-blocks local, expect one or two peer receives for a cold mixed block')
    parser.add_argument('--mixed-zero-head', choices=('local', 'peer'),
                        help='check a zero head and populated tail with source return or minority refusal')
    parser.add_argument('--source-connect-cut', action='store_true',
                        help='refuse two cold connects, then restore the peer on the same direct Linux descriptor')
    parser.add_argument('--source-reply-cut', action='store_true',
                        help='withhold one authenticated frame reply before the sink posts its receive')
    parser.add_argument('--sink-ready-pipe-full', action='store_true',
                        help='with --sink-ready-cut, fill sink stderr after the warm guard')
    parser.add_argument('--sink-ready-cut', action='store_true',
                        help='withhold the sink READY after posting a receive, before the source can SEND')
    parser.add_argument('--fragment-control-cut', action='store_true',
                        help='interrupt the sink pair lookup between two received fragments of one cold read')
    parser.add_argument('--fragment-recall', action='store_true',
                        help='queue a writer between RXE fragments of one direct read')
    parser.add_argument('--handoff', action='store_true', help='queue a writer after exact RXE readback')
    parser.add_argument('--writer-host-refusal', action='store_true',
                        help='refuse an incompatible writer without spending its activation, grant or ticket')
    parser.add_argument('--late-writer-pipe-full', action='store_true',
                        help='with --late-writer-host-refusal, leave writer stderr full and blocking')
    parser.add_argument('--late-writer-host-refusal', action='store_true',
                        help='return an unused writer grant when ublk control fails after acquisition')
    parser.add_argument('--writer-machine-cut', action='store_true',
                        help='cut the writer VM with its grant held; refuse another writer before and after voter reopen')
    parser.add_argument('--writer-reboot-recovery', action='store_true',
                        help='with --writer-machine-cut, reboot the original holder and require exact return and successor')
    parser.add_argument('--writer-reboot-reissue', action='store_true',
                        help='expire the original writer leaf before rebooted recovery')
    parser.add_argument('--live-writer-pipe-full', action='store_true',
                        help='with --writer-handoff, fill writer stderr after syncing data')
    parser.add_argument('--writer-handoff', action='store_true', help='recall a live writer with a retained Linux opener')
    parser.add_argument('--cancel-writer-ticket', action='store_true',
                        help='recover the exact abandoned writer ticket after the waiter kernel is killed')
    parser.add_argument('--cancel-ticket-stdout-full', action='store_true',
                        help='send the first exact cancellation receipt to /dev/full; requires --cancel-writer-ticket')
    parser.add_argument('--cancel-after-expiry', action='store_true',
                        help='with --cancel-writer-ticket, advance all recovery kernels past the original writer leaf')
    parser.add_argument('--cache-return-check', action='store_true',
                        help='check managed cache drain before a handoff, and no return on failed drain')
    parser.add_argument('--recall-cache', choices=('released', 'held'),
                        help='check the managed RAM slot while the recalled Linux opener is still live')
    parser.add_argument('--idle-reader-return', action='store_true',
                        help='start a reader without a paired source grant; check return and a distinct writer')
    parser.add_argument('--idle-reader-pipe-full', action='store_true',
                        help='with --idle-reader-return, leave the reader stderr pipe full and blocking')
    parser.add_argument('--invalid-ram-pipe', choices=('control', 'check'),
                        help='exercise invalid RAM policy with a full reader stderr pipe')
    parser.add_argument('--reader-source-name', action='store_true',
                        help='refuse a wrong source name, then read with the corrected route')
    parser.add_argument('--reader-host-refusal', action='store_true',
                        help='refuse a noncharacter ublk control path before contacting voters')
    parser.add_argument('--late-reader-host-refusal', action='store_true',
                        help='mask ublk control after grant acquisition; check exact return and writer handoff')
    parser.add_argument('--reader-start-stop', action='store_true',
                        help='stop the reader while its pre-device source check is pending')
    parser.add_argument('--same-dataset-peer-ram', action='store_true',
                        help='deny a concurrent same-dataset peer cache, then reuse the allowance after return')
    parser.add_argument('--failed-drain', action='store_true', help='keep an opener beyond the recalled reader’s drain deadline')
    parser.add_argument('--accel', choices=['kvm', 'tcg'], default='kvm')
    parser.add_argument('--rxe-route-trace', action='store_true',
                        help='trace RXE resolver and queue setup in reader and source consoles')
    parser.add_argument('--first-rx-route-cut', action='store_true',
                        help='restore the reader IPv6 route after the first real RDMA route error')
    parser.add_argument('--switch-trace', type=Path, metavar='NEW_FILE',
                        help='record TCP metadata on voter, holder and frame control ports after each uninjected switch send')
    parser.add_argument('--peer-ram-timing', action='store_true',
                        help='time first and repeat direct reads in the same-dataset RAM scenario')
    parser.add_argument('--peer-ram-change-count', action='store_true',
                        help='refuse a count change while the peer cache holds its node reservation')
    parser.add_argument('--peer-ram-replace-limit', action='store_true',
                        help='atomically replace the host count file before the same-dataset contender starts')
    parser.add_argument('--peer-ram-process-loss', action='store_true',
                        help='kill the warm owner in the same-dataset RAM scenario and check the lost grant')
    parser.add_argument('--peer-ram-all-voters', action='store_true',
                        help='restart all original voters before admitting the same-dataset successor')
    opts = parser.parse_args()
    if opts.ublk != 'builtin' and not opts.ublk.is_file():
        parser.error('ublk must be a matching module file or builtin')
    if opts.rxe_driver == 'builtin' and not opts.rxe_root:
        parser.error('--rxe-driver builtin requires --rxe-root')
    if opts.measure_read:
        require(opts.rxe_root and 2 <= opts.blocks <= 64 and
                all(value is not True or name == 'measure_read' for name, value in vars(opts).items()) and
                opts.rxe_mapped_gid is None and opts.reader_cache_frames is None and opts.reader_host_ram == 'none',
                '--measure-read needs an ordinary RXE recovery with 2–64 blocks and no perturbations')
    if opts.source_witness_leader_cut:
        require(opts.blocks == 2 and opts.rxe_root and opts.switch_trace and
                not any(value is True and name != 'source_witness_leader_cut' for name, value in vars(opts).items()),
                '--source-witness-leader-cut requires RXE, --blocks 2 and --switch-trace without another scenario')
    require(not opts.peer_ram_change_count or (opts.same_dataset_peer_ram and not (
            opts.peer_ram_timing or opts.peer_ram_replace_limit or opts.peer_ram_process_loss or opts.peer_ram_all_voters)),
            '--peer-ram-change-count requires --same-dataset-peer-ram without other variants')
    require(not opts.peer_ram_replace_limit or (opts.same_dataset_peer_ram and not (
            opts.peer_ram_timing or opts.peer_ram_process_loss or opts.peer_ram_all_voters)),
            '--peer-ram-replace-limit requires --same-dataset-peer-ram without other variants')
    require(not opts.peer_ram_process_loss or (opts.same_dataset_peer_ram and not opts.peer_ram_timing),
            '--peer-ram-process-loss requires --same-dataset-peer-ram without timing')
    require(not opts.peer_ram_all_voters or (opts.same_dataset_peer_ram and not opts.peer_ram_timing),
            '--peer-ram-all-voters requires --same-dataset-peer-ram without timing')
    require(not opts.zero_blocks or opts.source_return, '--zero-blocks requires --source-return')
    require(not opts.mixed_zero_tail or opts.zero_blocks == 'local', '--mixed-zero-tail requires --zero-blocks local')
    require(not opts.mixed_zero_head or (opts.blocks == 2 and not opts.mixed_zero_tail and
            ((opts.source_return and opts.zero_blocks == 'local' and not opts.minority_read) or
             (opts.mixed_zero_head == 'local' and opts.minority_read and not opts.source_return))),
            '--mixed-zero-head needs two blocks with --source-return --zero-blocks local or --minority-read')
    require(not opts.peer_ram_timing or opts.same_dataset_peer_ram,
            '--peer-ram-timing requires --same-dataset-peer-ram')
    require(not opts.replacement_expiry or (opts.block_replace and not opts.rebuild_promoted_member and not opts.replacement_reader),
            '--replacement-expiry requires --block-replace without another replacement scenario')
    if opts.hold_source_recall:
        require(opts.rxe_root and opts.switch_trace and opts.blocks == 2 and
                not any(type(v) is bool and v for v in vars(opts).values()) and
                opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                '--hold-source-recall requires RXE, --switch-trace and two blocks without other scenario or cache options')
    require(not opts.rebuild_after_expiry or (opts.member_rebuild or opts.promoted_consensus_reissue),
            '--rebuild-after-expiry requires --member-rebuild or --promoted-consensus-reissue')
    require(not opts.rebuild_stdout_full or opts.member_rebuild or opts.rebuild_promoted_member,
            '--rebuild-stdout-full requires --member-rebuild or --rebuild-promoted-member')
    require(not opts.rebuild_promoted_member or opts.block_replace,
            '--rebuild-promoted-member requires --block-replace')
    if opts.promoted_service_reissue or opts.promoted_consensus_reissue:
        require(opts.block_replace and opts.saved_successor_route and not opts.consensus_reissue
                and not (opts.promoted_service_reissue and opts.promoted_consensus_reissue),
                'promoted reissue checks require separate saved replacement route scenarios')
    if opts.saved_successor_route or opts.live_block_promotion:
        require(opts.block_replace and not (opts.replacement_expiry or opts.rebuild_promoted_member or opts.replacement_reader
                or opts.check_promoted_service or opts.check_promoted_consensus
                or (opts.saved_successor_route and opts.live_block_promotion)),
                '--saved-successor-route and --live-block-promotion each require --block-replace without another replacement scenario')
    if opts.check_promoted_service or opts.check_promoted_consensus:
        require(opts.block_replace and not (opts.replacement_expiry or opts.rebuild_promoted_member or opts.replacement_reader
                or (opts.check_promoted_service and opts.check_promoted_consensus)),
                'the promoted identity check requires --block-replace without another replacement scenario')
    if opts.reader_acquire_cut:
        other = [name for name, value in vars(opts).items()
                 if type(value) is bool and value and name != 'reader_acquire_cut']
        require(opts.blocks == 2 and opts.rxe_root and not other and
                opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                '--reader-acquire-cut requires RXE and --blocks 2 without another scenario')
    require(not opts.idle_reader_pipe_full or opts.idle_reader_return,
            '--idle-reader-pipe-full requires --idle-reader-return')
    if opts.idle_reader_return or opts.reader_start_stop or opts.late_reader_host_refusal or opts.reader_host_refusal:
        selected = next(name for name in ('idle_reader_return', 'reader_start_stop', 'late_reader_host_refusal', 'reader_host_refusal')
                        if getattr(opts, name))
        conflicting = {name for name, value in vars(opts).items()
                       if type(value) is bool and value and name not in (selected, 'idle_reader_pipe_full')}
        require(opts.rxe_root and opts.blocks == 2 and not conflicting and
                opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                f'--{selected.replace("_", "-")} requires RXE and --blocks 2 without other scenario or cache options')
        opts.reader_host_ram = 'free'
    if opts.same_dataset_peer_ram:
        conflicting = {name for name, value in vars(opts).items()
                       if type(value) is bool and value and name not in (
                           'same_dataset_peer_ram', 'peer_ram_timing', 'peer_ram_replace_limit',
                           'peer_ram_process_loss', 'peer_ram_all_voters', 'peer_ram_change_count')}
        require(opts.rxe_root and opts.blocks == 3 and not conflicting and
                opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                '--same-dataset-peer-ram requires RXE and --blocks 3 without other scenario or cache options')
        opts.reader_host_ram = 'free'
        opts.reader_cache_frames = 2
    require(not opts.sink_ready_pipe_full or opts.sink_ready_cut,
            '--sink-ready-pipe-full requires --sink-ready-cut')
    require(not (opts.source_reply_cut and opts.sink_ready_cut), 'cut either the source reply or the sink READY')
    require(not (opts.source_reply_cut or opts.sink_ready_cut) or (opts.rxe_root and opts.blocks == 2 and not (
            opts.rxe_cut or opts.leader_cut or opts.minority_read or opts.warm_minority_read or opts.handoff or
            opts.failed_drain or opts.issue_cut or opts.fragment_control_cut or opts.write_cut or opts.return_cut or
            opts.source_return or opts.source_connect_cut or opts.writer_leader_cut or opts.minority_write)),
            'peer control cuts require RXE and --blocks 2 without another fault or handoff')
    require(not opts.source_return or (opts.rxe_root and opts.blocks == 2 and not (
            opts.rxe_cut or opts.leader_cut or opts.minority_read or opts.warm_minority_read or opts.handoff or
            opts.failed_drain or opts.issue_cut or opts.fragment_control_cut or opts.write_cut or opts.return_cut or
            opts.source_connect_cut or opts.writer_leader_cut or opts.minority_write)),
            '--source-return requires RXE and --blocks 2 without another fault or handoff')
    require(not opts.source_connect_cut or (opts.rxe_root and opts.blocks == 2 and not (
            opts.rxe_cut or opts.leader_cut or opts.minority_read or opts.warm_minority_read or opts.handoff or
            opts.failed_drain or opts.issue_cut or opts.fragment_control_cut or opts.write_cut or opts.return_cut)),
            '--source-connect-cut requires RXE and --blocks 2 without another fault or handoff')
    require(not opts.rxe_cut or opts.rxe_root, '--rxe-cut requires --rxe-root')
    require(not opts.rxe_source_kill or (opts.rxe_cut and not (
            opts.minority_read or opts.write_cut or opts.return_cut)),
            '--rxe-source-kill requires --rxe-cut alone or with --withdraw')
    require(not opts.handoff or (opts.rxe_root and not opts.rxe_cut and opts.blocks < 1024),
            '--handoff requires healthy RXE and room for one additional test block')
    require(not opts.withdraw or opts.rxe_cut, '--withdraw requires --rxe-cut')
    require(not opts.leader_cut or (opts.rxe_root and not opts.rxe_cut and not opts.handoff and opts.blocks >= 2),
            '--leader-cut requires healthy RXE and at least two blocks')
    require(not (opts.attach_leader_cut and opts.fragment_leader_cut),
            'choose one reader leader-cut boundary')
    require(not (opts.attach_leader_cut or opts.fragment_leader_cut) or
            (opts.leader_cut and not (opts.write_cut or opts.return_cut)),
            'reader leader-cut variants require --leader-cut with no write or return cut')
    require(not opts.failed_drain or (opts.rxe_root and not (opts.rxe_cut or opts.handoff or opts.leader_cut)),
            '--failed-drain requires healthy RXE and no other fault or handoff option')
    require(not opts.cache_return_check or opts.handoff or opts.failed_drain,
            '--cache-return-check requires --handoff or --failed-drain')
    require(not opts.recall_cache or (opts.failed_drain and opts.cache_return_check
                                     and opts.reader_host_ram == 'free' and opts.reader_cache_frames == 2),
            '--recall-cache requires --failed-drain --cache-return-check --reader-host-ram free --reader-cache-frames 2')
    require(not opts.minority_read or (opts.rxe_root and opts.blocks >= 2 and
                                      not (opts.rxe_cut or opts.handoff or opts.leader_cut or opts.failed_drain or opts.warm_minority_read)),
            '--minority-read requires RXE, at least two blocks and no other fault or handoff option')
    require(not opts.source_raft_split or (opts.minority_read and opts.blocks == 2 and
            opts.mixed_zero_head == 'local' and opts.switch_trace),
            '--source-raft-split requires --minority-read --blocks 2 --mixed-zero-head local and --switch-trace')
    require(not opts.warm_witness_route_cut or (opts.minority_read and opts.blocks == 2 and
            opts.switch_trace and not opts.source_raft_split),
            '--warm-witness-route-cut requires --minority-read --blocks 2 --switch-trace without a source Raft cut')
    if opts.rxe_route_trace:
        require(opts.rxe_root and opts.switch_trace and
                not any(value is True and name not in ('rxe_route_trace', 'minority_read', 'first_rx_route_cut')
                        for name, value in vars(opts).items()),
                '--rxe-route-trace requires a plain RXE restart or --first-rx-route-cut, and --switch-trace')
    require(not opts.first_rx_route_cut or (opts.minority_read and opts.blocks == 2 and opts.switch_trace and
            not (opts.source_raft_split or opts.warm_witness_route_cut)),
            '--first-rx-route-cut requires --minority-read --blocks 2 --switch-trace without another route cut')
    if opts.read_window_order:
        require(opts.warm_minority_read and opts.reader_host_ram == 'none' and opts.blocks == 2 and
                opts.reader_cache_frames is None and not opts.peer_resident_bytes and
                not any(value is True and name != 'warm_minority_read' for name, value in vars(opts).items()),
                '--read-window-order requires --warm-minority-read --blocks 2 without other scenarios')
    if opts.peer_resident_bytes:
        require(opts.warm_minority_read and opts.reader_host_ram == 'free' and opts.blocks == 32 and
                opts.reader_cache_frames is None and not any(value is True and name != 'warm_minority_read'
                    for name, value in vars(opts).items()),
                '--peer-resident-bytes requires RXE warm minority, free host RAM and 32 blocks')
    require(not opts.warm_minority_read or (opts.rxe_root and (opts.blocks <= 16 or opts.peer_resident_bytes) and
                                           not (opts.rxe_cut or opts.leader_cut or opts.handoff or opts.failed_drain)),
            '--warm-minority-read requires RXE and an allowed block count with no other fault or handoff option')
    require(not opts.write_cut or (opts.blocks == 2 and not opts.return_cut),
            '--write-cut requires --blocks 2 without a simultaneous return cut')
    if opts.write_route_cut:
        other = [name for name, value in vars(opts).items()
                 if type(value) is bool and value and name != 'write_route_cut']
        require(opts.blocks == 2 and opts.rxe_root and not other and
                opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                '--write-route-cut requires RXE and --blocks 2 without another scenario')
    require(not opts.write_leader_cut or (opts.write_cut and opts.rxe_root),
            '--write-leader-cut requires --write-cut and recovery over RXE')
    require(not opts.reader_control_cut or opts.warm_minority_read,
            '--reader-control-cut requires --warm-minority-read')
    require(not opts.read_probe_cut or (opts.warm_minority_read and not opts.reader_control_cut and
                                      opts.reader_cache_frames is None),
            '--read-probe-cut requires --warm-minority-read with the default cache and no other reader fault')
    require(not opts.successor_read_probe_cut or (opts.issue_cut and not opts.read_probe_cut),
            '--successor-read-probe-cut requires --issue-cut and no reader probe cut')
    require(opts.read_probe_streams == 1 or opts.read_probe_cut or opts.successor_read_probe_cut,
            '--read-probe-streams requires a read probe cut')
    require(not opts.fragment_recall or (opts.rxe_root and opts.blocks == 2 and not (
            opts.rxe_cut or opts.leader_cut or opts.minority_read or opts.warm_minority_read or opts.handoff or
            opts.failed_drain or opts.issue_cut or opts.fragment_control_cut or opts.write_cut or opts.return_cut or
            opts.source_return or opts.source_connect_cut or opts.source_reply_cut or opts.sink_ready_cut or
            opts.writer_leader_cut or opts.minority_write)),
            '--fragment-recall requires RXE and --blocks 2 without another fault or handoff')
    require(not opts.fragment_control_cut or (opts.rxe_root and not (
            opts.minority_write or opts.rxe_cut or opts.leader_cut or opts.minority_read or opts.warm_minority_read or
            opts.write_cut or opts.return_cut or opts.issue_cut or opts.handoff or opts.failed_drain)),
            '--fragment-control-cut requires RXE and no simultaneous fault or handoff')
    require(not opts.pair_refill or (opts.source_return and opts.mixed_zero_tail == 'local' and
            opts.reader_cache_frames == 2),
            '--pair-refill requires --source-return --mixed-zero-tail local --reader-cache-frames 2')
    require(opts.reader_cache_frames is None or opts.same_dataset_peer_ram or opts.pair_refill or opts.recall_cache or
            (opts.warm_minority_read and opts.blocks >= 2 and not opts.reader_control_cut),
            '--reader-cache-frames requires --warm-minority-read with at least two blocks and no control cut')
    require(opts.idle_reader_return or opts.reader_start_stop or opts.late_reader_host_refusal or opts.reader_host_refusal or opts.reader_host_ram == 'none' or opts.reader_cache_frames == 2 or opts.peer_resident_bytes or
            (opts.reader_host_ram == 'free' and opts.reader_cache_frames == 1) or
            opts.reader_host_ram == 'initialize-guard',
            '--reader-host-ram requires two frames (free also accepts one frame)')
    require(not opts.reader_host_ram.startswith('fuse-') or not (
            opts.minority_write or opts.writer_leader_cut or opts.write_cut or opts.return_cut or
            opts.issue_cut or opts.reader_control_cut or opts.read_probe_cut or opts.source_connect_cut),
            'mixed host RAM requires the unmodified reader and writer routes')
    if opts.reader_host_ram == 'fuse-reader-loss':
        require(opts.warm_minority_read and opts.reader_cache_frames == 2 and opts.blocks == 3 and
                not any(value is True and name != 'warm_minority_read' for name, value in vars(opts).items()),
                'mixed reader loss requires --warm-minority-read --reader-cache-frames 2 --blocks 3 without other scenarios')
    if opts.reader_host_ram == 'initialize-guard':
        require(opts.warm_minority_read and opts.reader_cache_frames is None and opts.blocks == 2 and
                not any(value is True and name != 'warm_minority_read' for name, value in vars(opts).items()),
                'RAM initialization guard requires --warm-minority-read --blocks 2 without other scenarios')
    if opts.reader_host_ram in ('peer-last', 'peer-full'):
        require(opts.warm_minority_read and opts.reader_cache_frames == 2 and opts.blocks == 2 and
                not any(value is True and name != 'warm_minority_read' for name, value in vars(opts).items()),
                'peer cell pressure requires --warm-minority-read --reader-cache-frames 2 --blocks 2 without other scenarios')
    require(not opts.issue_cut or (opts.rxe_root and opts.blocks < 1024 and
                                  not (opts.handoff or opts.rxe_cut or opts.leader_cut or opts.failed_drain or
                                       opts.minority_read or opts.warm_minority_read)),
            '--issue-cut requires healthy RXE and room for one additional test block')
    require(not opts.volume_status_stdout_full or (opts.minority_write and not opts.minority_writer_trace_pipe),
            '--volume-status-stdout-full requires --minority-write without the writer trace pipe')
    require(not opts.minority_writer_trace_pipe or opts.minority_write,
            '--minority-writer-trace-pipe requires --minority-write')
    require(not opts.minority_write or (opts.blocks == 1 and not (
            opts.rxe_cut or opts.leader_cut or opts.minority_read or opts.warm_minority_read or
            opts.write_cut or opts.return_cut or opts.issue_cut or opts.handoff or opts.failed_drain)),
            '--minority-write requires --blocks 1 and no simultaneous fault or handoff')
    require(not opts.writer_leader_cut or (opts.blocks == 2 and not (
            opts.minority_write or opts.rxe_cut or opts.leader_cut or opts.minority_read or opts.warm_minority_read or
            opts.write_cut or opts.return_cut or opts.issue_cut or opts.handoff or opts.failed_drain or
            opts.fragment_control_cut)), '--writer-leader-cut requires --blocks 2 and no simultaneous fault or handoff')
    require(not opts.live_writer_pipe_full or opts.writer_handoff,
            '--live-writer-pipe-full requires --writer-handoff')
    require(not opts.planned_recall_stdout_full or opts.planned_recall,
            '--planned-recall-stdout-full requires --planned-recall')
    require(not opts.writer_reboot_reissue or opts.writer_reboot_recovery,
            '--writer-reboot-reissue requires --writer-reboot-recovery')
    require(not opts.writer_reboot_recovery or opts.writer_machine_cut,
            '--writer-reboot-recovery requires --writer-machine-cut')
    if opts.writer_handoff or opts.planned_recall or opts.writer_machine_cut or opts.cancel_writer_ticket:
        selected = next(name for name in ('writer_handoff', 'planned_recall', 'writer_machine_cut', 'cancel_writer_ticket')
                        if getattr(opts, name))
        allowed = {selected}
        if selected == 'cancel_writer_ticket':
            allowed.add('cancel_ticket_stdout_full')
            allowed.add('cancel_after_expiry')
        if selected == 'planned_recall':
            allowed.add('planned_recall_stdout_full')
        if selected == 'writer_machine_cut':
            allowed.update({'writer_reboot_recovery', 'writer_reboot_reissue'})
        if selected == 'writer_handoff':
            allowed.add('live_writer_pipe_full')
        conflicting = {name for name, value in vars(opts).items()
                       if type(value) is bool and value and name not in allowed}
        require(opts.blocks == 2 and not conflicting and opts.reader_host_ram == 'none' and
                opts.reader_cache_frames is None and (not (opts.planned_recall or opts.writer_machine_cut or opts.cancel_writer_ticket) or not opts.rxe_root),
                f'--{selected.replace("_", "-")} requires --blocks 2 without other scenarios')
    if opts.seed_install_interrupt:
        conflicting = {name for name, value in vars(opts).items()
                       if type(value) is bool and value and name != 'seed_install_interrupt'}
        require(not conflicting and not opts.rxe_root and opts.reader_host_ram == 'none',
                '--seed-install-interrupt is a separate provisioning check')
    require(not opts.return_stdout_full or opts.return_recovery,
            '--return-stdout-full requires --return-recovery')
    require(not opts.retire_stdout_full or opts.holder_retirement,
            '--retire-stdout-full requires --holder-retirement')
    require(not opts.maintenance_stdout_full or opts.maintenance_hold,
            '--maintenance-stdout-full requires --maintenance-hold')
    if opts.replace_stdout_full:
        require(opts.block_replace and not any(value is True for name, value in vars(opts).items()
                                               if name not in {'block_replace', 'replace_stdout_full'}),
                '--replace-stdout-full requires plain --block-replace')
    for lag in ('lagging_replacement', 'lagging_original'):
        if getattr(opts, lag):
            require(opts.block_replace and not any(value is True for name, value in vars(opts).items()
                                                   if name not in {'block_replace', lag}),
                    f'--{lag.replace("_", "-")} requires plain --block-replace')
    require(not opts.learner_stdout_full or opts.block_learner,
            '--learner-stdout-full requires --block-learner')
    offline_check = next((name for name in ('return_recovery', 'return_renewal', 'return_reissue', 'roster_drift', 'holder_retirement', 'holder_expiry', 'operator_expiry',
                                            'consensus_expiry', 'service_expiry', 'service_reissue', 'live_consensus_expiry', 'live_consensus_leader_expiry',
                                            'live_service_expiry', 'client_service_expiry', 'credential_preflight', 'member_rebuild',
                                            'maintenance_hold', 'block_learner', 'block_replace', 'consensus_reissue', 'linux_zeroout')
                          if getattr(opts, name)), None)
    require(not opts.late_writer_pipe_full or opts.late_writer_host_refusal,
            '--late-writer-pipe-full requires --late-writer-host-refusal')
    if opts.writer_host_refusal or opts.late_writer_host_refusal:
        mode = 'late_writer_host_refusal' if opts.late_writer_host_refusal else 'writer_host_refusal'
        conflicting = {name for name, value in vars(opts).items()
                       if type(value) is bool and value and name not in (mode, 'late_writer_pipe_full')}
        require(opts.blocks == 2 and not conflicting and not opts.rxe_root,
                f'--{mode.replace("_", "-")} requires the isolated two-block writer fixture')
    require(not opts.cancel_ticket_stdout_full or (opts.cancel_writer_ticket and not opts.cancel_after_expiry),
            '--cancel-ticket-stdout-full requires --cancel-writer-ticket without --cancel-after-expiry')
    if opts.cancel_after_expiry:
        conflicting = {name for name, value in vars(opts).items() if type(value) is bool and value
                       and name not in {'cancel_writer_ticket', 'cancel_after_expiry'}}
        require(opts.cancel_writer_ticket and opts.blocks == 2 and not conflicting and not opts.rxe_root,
                '--cancel-after-expiry requires the isolated two-block writer-ticket case')
    if offline_check:
        selected = offline_check
        allowed = {selected, 'rebuild_promoted_member', 'replacement_reader', 'replacement_expiry',
                   'check_promoted_service', 'check_promoted_consensus', 'saved_successor_route',
                   'live_block_promotion', 'consensus_reissue', 'promoted_service_reissue', 'promoted_consensus_reissue'} if selected == 'block_replace' else {selected}
        if selected == 'return_recovery':
            allowed.add('return_stdout_full')
        if selected == 'holder_retirement':
            allowed.add('retire_stdout_full')
        if selected == 'maintenance_hold':
            allowed.add('maintenance_stdout_full')
        if selected == 'block_replace':
            allowed.update({'replace_stdout_full', 'lagging_replacement', 'lagging_original'})
        if selected == 'block_learner':
            allowed.add('learner_stdout_full')

        if selected in ('block_replace', 'member_rebuild'):
            allowed.update({'rebuild_after_expiry', 'rebuild_stdout_full'})
        conflicting = {name for name, value in vars(opts).items()
                       if type(value) is bool and value and name not in allowed}
        require(opts.blocks == 2 and not conflicting and (opts.service_reissue or bool(opts.rxe_root) == opts.replacement_reader) and
                opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                f'--{selected.replace("_", "-")} requires --blocks 2 and RXE only with --replacement-reader')
    if opts.replacement_reader:
        require(offline_check == 'block_replace' and not opts.rebuild_promoted_member,
                '--replacement-reader requires --block-replace with RXE and no member rebuild')
        opts.reader_cache_frames = 2
    for check in ('credential_stdout_full', 'deployment_stdout_full'):
        if getattr(opts, check):
            require(opts.blocks == 2 and not opts.rxe_root and
                    not any(value is True for name, value in vars(opts).items() if name != check),
                    f'--{check.replace("_", "-")} requires an isolated two-block case')
    if opts.geometry_local:
        require(opts.blocks == 2 and opts.member_mib == 192 and not opts.rxe_root and
                [key for key, value in vars(opts).items() if type(value) is bool and value] == ['geometry_local'],
                'geometry requires an isolated two-block case and 192 MiB members')
    if opts.source_route_expiry:
        require(opts.blocks == 2 and opts.rxe_root and
                not any(type(v) is bool and v for v in vars(opts).values()) and
                opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                '--source-route-expiry requires the isolated two-block RXE fixture')
    for recovery in ('reader_return_reissue', 'source_return_reissue', 'source_pipe_full',
                     'source_pair_cut', 'source_port_busy', 'source_state_missing',
                     'source_client_only', 'reader_source_name', 'rxe_mapped_gid'):
        if getattr(opts, recovery):
            conflicting = {name for name, value in vars(opts).items()
                           if type(value) is bool and value and name != recovery}
            require(opts.blocks == 2 and opts.rxe_root and not conflicting and
                    (not opts.rxe_mapped_gid or recovery == 'rxe_mapped_gid') and
                    opts.reader_host_ram == 'none' and opts.reader_cache_frames is None,
                    f'--{recovery.replace("_", "-")} requires the isolated two-block RXE fixture')
    if opts.invalid_ram_pipe:
        require(opts.blocks == 2 and opts.rxe_root and opts.reader_host_ram == 'none' and
                opts.reader_cache_frames is None and not any(value is True for value in vars(opts).values()),
                '--invalid-ram-pipe requires an isolated RXE two-block run')
    opts.guests = (7 if opts.invalid_ram_pipe or opts.reader_return_reissue or opts.source_return_reissue else 3 if opts.credential_preflight else 7 if opts.geometry_local else 1 if opts.seed_install_interrupt else 7 if opts.replacement_reader else 6 if opts.cancel_writer_ticket or opts.writer_machine_cut or opts.writer_host_refusal or opts.late_writer_host_refusal or opts.maintenance_hold or opts.block_learner or opts.block_replace else
                   6 if opts.return_reissue or opts.holder_expiry or opts.operator_expiry or opts.consensus_expiry or opts.service_expiry or opts.service_reissue or opts.live_consensus_expiry else
                   5 if opts.minority_write or opts.writer_handoff or opts.planned_recall or offline_check else 8 if opts.issue_cut else
                   7 if opts.reader_host_ram == 'fuse-reader-loss' or opts.same_dataset_peer_ram or opts.idle_reader_return or opts.reader_start_stop or opts.late_reader_host_refusal or opts.reader_host_refusal or opts.handoff or opts.source_return or opts.minority_read or opts.source_reply_cut or opts.sink_ready_cut or opts.fragment_recall or opts.withdraw or opts.failed_drain else 6)
    require(',' not in str(opts.out), 'image paths cannot contain comma')
    require(96 <= opts.member_mib <= 2048, 'member capacity out of range')
    # Account for guest state, retained trial members and staging.
    member_images = (3 + 2 * int(opts.block_learner or opts.block_replace) +
                     int(opts.member_rebuild or opts.rebuild_promoted_member or opts.rebuild_after_expiry))
    state_mib = 128 if opts.writer_reboot_recovery else 384
    estimate = (((opts.guests + int(opts.block_learner or opts.block_replace)) * state_mib + member_images * opts.member_mib + 128) << 20) + 10 * opts.cli.stat().st_size
    require(shutil.disk_usage(opts.out.parent).free > estimate, 'insufficient space for private VM images')
    os.umask(0o077)
    opts.out.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(prefix='staging-', dir=opts.out) as temp:
        tmp = Path(temp)
        if opts.geometry_local:
            control = tmp / 'unbound-control.raw'
            with control.open('xb') as f:
                f.truncate(192 << 20)
            target = 'tidelocalgeometry/test'
            quiet(opts.cli, 'pool', 'create', 'tidelocalgeometry', '--no-mount', '--file-devices', '--devices', control)
            quiet(opts.cli, 'volume', 'create', target, '--size', str(64 << 20), '--devices', control)
            for size in (128 << 20, 32 << 20):
                out = json.loads(sp.check_output([opts.cli, 'volume', 'resize', target, '--size', str(size), '--devices', control, '--json']))
                verified = json.loads(sp.check_output([opts.cli, 'cluster', 'volume-seed', target, '--devices', control]))
                require(out['ok'] is True and out['size'] == size and verified['volume_bytes'] == size, 'unbound resize control')
                print(f'HOST: exact unbound resize to {size} bytes after reopening', flush=True)
            snapshot = target + '@localonly'
            quiet(opts.cli, 'snapshot', 'create', snapshot, '--devices', control)
            inventory = sp.check_output([opts.cli, 'snapshot', 'list', 'tidelocalgeometry', '--devices', control], text=True)
            require("volume snapshot 'test@localonly' source='test' kind=volume" in inventory, f'unbound snapshot control did not reopen: {inventory!r}')
            print('HOST: unbound snapshot created and listed after reopening', flush=True)
            quiet(opts.cli, 'volume', 'resize', target, '--size', str(64 << 20), '--devices', control)
            quiet(opts.cli, 'snapshot', 'rollback', snapshot, '--devices', control)
            verified = json.loads(sp.check_output([opts.cli, 'cluster', 'volume-seed', target, '--devices', control]))
            refreshed = sp.check_output([opts.cli, 'snapshot', 'list', 'tidelocalgeometry', '--devices', control], text=True)
            require(verified['volume_bytes'] == 32 << 20 and refreshed == inventory,
                    'unbound rollback did not restore the 32 MiB geometry and retain its snapshot')
            print('HOST: unbound rollback restored 32 MiB and retained the exact snapshot inventory after reopen', flush=True)
        seed = tmp / 'seed.img'
        with seed.open('xb') as f:
            f.truncate(opts.member_mib << 20)
        target = 'tidecutseed/test'
        quiet(opts.cli, 'pool', 'create', 'tidecutseed', '--no-mount', '--file-devices', '--devices', seed)
        quiet(opts.cli, 'volume', 'create', target, '--size', str(64 << 20), '--devices', seed)
        if opts.geometry_local:
            quiet(opts.cli, 'snapshot', 'create', target + '@before-enrollment', '--devices', seed)
        report = json.loads(sp.check_output([opts.cli, 'cluster', 'volume-seed', target, '--devices', seed]))
        pool, dataset, genesis = (report[k] for k in ('pool_id', 'dataset_id', 'root'))
        require(all(re.fullmatch(r'[0-9a-f]{32}', v) for v in (pool, dataset)) and
                re.fullmatch(r'[0-9a-f]{64}', genesis) and report['volume_bytes'] == 64 << 20,
                'malformed seed domain or unexpected capacity')
        for slot in range(1, opts.guests + 1):
            state = opts.out / f'state-{slot}.raw'
            with state.open('xb') as f:
                f.truncate(state_mib << 20)
            quiet('mkfs.ext4', '-q', '-F', state)
            if slot <= 3 or ((opts.block_learner or opts.block_replace) and slot == 6):
                pool_disk = opts.out / f'pool-{slot}.raw'
                with pool_disk.open('xb') as f:
                    f.truncate(opts.member_mib << 20)
        (opts.out / 'domain').write_text(f'{pool}/{dataset} {genesis}\n')
        expiry_window = stage(opts, report, tmp)
        with (opts.out / 'sha256.txt').open('x') as out:
            if opts.rxe_root:
                print(f'rxe: {opts.rxe_driver}', file=out)
            for p in (opts.cli, opts.kernel, opts.ublk, seed):
                if p == 'builtin':
                    print('ublk: builtin (included in the kernel hash)', file=out)
                    continue
                with p.open('rb') as f:
                    print(hashlib.file_digest(f, 'sha256').hexdigest(), p.name, file=out)
        run(opts, tmp, expiry_window)


if __name__ == '__main__':
    main()
