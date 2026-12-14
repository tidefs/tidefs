# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import os
import re
import subprocess as sp


def probe_ranges(ctl):
    def binutils(tool, *flags):
        return sp.check_output([tool, *flags, ctl], env=dict(os.environ, LC_ALL='C'),
                               text=True, timeout=15)

    symbols = [row for line in binutils('nm', '-S', '-n').splitlines()
               if len(row := line.split()) == 4 and row[2] in ('T', 't')]

    def symbol(pattern):
        (row,) = [row for row in symbols if pattern in row[3]]
        return row

    carrier = symbol('VfsLocalFileSystem$u20$as$u20$tidefs_vfs_engine..VfsEngine$GT$6syncfs17h')
    pool = symbol('4pool4Pool8sync_all17h')
    ack = symbol('PoolDatasetOwner20sync_mounted_barrier17h')
    def instructions(row):
        listing = binutils('objdump', '-d', '--no-show-raw-insn', f'--disassemble={row[3]}')
        assert 'file format elf64-x86-64' in listing, 'syncfs fault probe requires x86-64 ELF'
        return [(int(pc, 16), op, arg) for pc, op, arg in re.findall(
            r'^[ \t]*([0-9a-f]+):[ \t]+(\S+)(?:[ \t]+([^\n]*))?$', listing, re.M)]

    insns = instructions(ack)

    # A default PIE may call through the GOT. Accept only the loader's exact
    # relative relocation to a known function entry.
    relocations = {int(offset, 16): int(target, 16) for offset, target in re.findall(
        r'^([0-9a-f]+)\s+[0-9a-f]+\s+R_X86_64_RELATIVE[ \t]+([0-9a-f]+)[ \t]*$',
        binutils('readelf', '-rW'), re.M)}

    def called_entry(arg):
        direct = re.match(r'^([0-9a-f]+)\s+<', arg)
        if direct:
            return int(direct[1], 16)
        got = re.match(r'^\*[^\s]+\(%rip\)\s+#\s+([0-9a-f]+)\s+<', arg)
        if got:
            return relocations.get(int(got[1], 16))
        return None

    calls = [(pc, insns[i+1][0], called_entry(arg))
             for i, (pc, op, arg) in enumerate(insns[:-1]) if op == 'call']
    # The current owner inlines commit_if_dirty into sync_mounted_barrier.
    # Its dirty path calls do_commit_with_purpose before the final sync.
    commit_symbols = (
        'PoolDatasetOwner22do_commit_with_purpose17h',
        'PoolDatasetOwner33do_commit_with_snapshot_admission17h',
        'PoolDatasetOwner12force_commit17h',
    )
    commit_entries = {int(row[0], 16) for row in symbols if any(p in row[3] for p in commit_symbols)}
    commits = [pc for pc, _, entry in calls if entry in commit_entries]
    assert len(commits) == 1, 'syncfs fault probe requires exactly one identifiable commit call'
    (commit,) = commits
    pool_entry = int(pool[0], 16)
    mounted = [row for row in symbols if 'PoolDatasetOwner19finish_mounted_sync17h' in row[3]]
    final_entries = {pool_entry, *(int(row[0], 16) for row in mounted)}
    runtime = [row for row in symbols if 'PoolRuntime25finish_local_carrier_sync17h' in row[3]]
    if runtime:
        (final_runtime,) = runtime
        # When finish_mounted_sync is inlined, the checked post-commit call
        # goes through PoolRuntime. Require its direct call to Pool::sync_all.
        targets = [called_entry(arg) for _, op, arg in instructions(final_runtime) if op == 'call']
        assert targets.count(pool_entry) == 1, 'runtime final sync does not call the exact Pool barrier'
        final_entries.add(int(final_runtime[0], 16))
    finalists = [(pc, ret) for pc, ret, entry in calls if pc > commit and entry in final_entries]
    if not finalists and len(mounted) == 1:
        targets = [called_entry(arg) for pc, op, arg in insns if pc > commit and op.startswith('jmp')]
        if targets.count(int(mounted[0][0], 16)) == 1:
            print('tail call to mounted final sync after commit', flush=True)
            return [':'.join(row[:2]) for row in (carrier, pool, mounted[0])]
    (sync, returned_at), = finalists
    assert int(ack[0], 16) <= commit < sync < returned_at < int(ack[0], 16) + int(ack[1], 16)
    print(f'final sync call {sync:x}; return PC {returned_at:x}', flush=True)
    return [':'.join(row[:2]) for row in (carrier, pool)] + [f'{returned_at:x}:1']
