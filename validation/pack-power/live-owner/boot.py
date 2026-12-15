import mmap, re, subprocess as sp, sys, time
from pathlib import Path

RAW_CHOICE_BYTES = 216

pack_case = sys.argv[2]
volatile_leaves = {'volatile-backing': 'ram0', 'null-blk-backing': 'nullb0',
                   'null-blk-named-backing': 'tidevolatile', 'scsi-debug-backing': 'sdb'}
barrier_case = pack_case in ('ext4-barrier-backing', 'ext4-barrier-loop-backing', 'btrfs-barrier-backing')

def start(mode):
    name = Path(f'{mode}.console')
    extra = []
    if pack_case in ('ext4-self-journal', 'ext4-loop-journal', 'ext4-independent-journal'):
        extra = ['-drive', 'file=journal-test.raw,format=raw,if=none,id=journal-test,cache=none',
                 '-device', 'virtio-blk-pci,drive=journal-test,serial=tidefs-pack-journal']
    if pack_case in ('ext4-self-journal', 'ext4-loop-journal'):
        extra += ['-drive', 'file=journal-spare.raw,format=raw,if=none,id=journal-spare,cache=none',
                  '-device', 'virtio-blk-pci,drive=journal-spare,serial=tidefs-pack-spare']
    if pack_case == 'f2fs-loop-backing':
        extra = ['-drive', 'file=f2fs-data.raw,format=raw,if=none,id=f2fs-data,cache=none',
                 '-device', 'virtio-blk-pci,drive=f2fs-data,serial=tidefs-pack-f2fs,logical_block_size=4096,physical_block_size=4096']
    if pack_case.startswith('xfs-'):
        extra = ['-drive', 'file=xfs-data.raw,format=raw,if=none,id=xfs-data,cache=none',
                 '-device', 'virtio-blk-pci,drive=xfs-data,serial=tidefs-pack-xfs-data',
                 '-drive', 'file=xfs-log.raw,format=raw,if=none,id=xfs-log,cache=none',
                 '-device', 'virtio-blk-pci,drive=xfs-log,serial=tidefs-pack-xfs-log']
    if pack_case == 'dm-snapshot-backing':
        for disk in ('snapshot-origin', 'snapshot-cow', 'cold-cow'):
            extra.extend(['-drive', f'file={disk}.raw,format=raw,if=none,id={disk},cache=none',
                          '-device', f'virtio-blk-pci,drive={disk},serial={disk}'])
    if pack_case == 'scsi-debug-backing':
        backing = ['-device', 'virtio-scsi-pci,id=pack-scsi',
                   '-device', 'scsi-hd,bus=pack-scsi.0,drive=backing,serial=tidefs-pack-verity']
    else:
        backing = ['-device', 'virtio-blk-pci,drive=backing,serial=tidefs-pack-verity']
    with name.open('xb') as log:
        vm = sp.Popen(['qemu-system-x86_64', '-nodefaults', '-no-reboot', '-display', 'none',
            '-serial', 'stdio', '-monitor', 'none', '-nic', 'none', '-m', '1536', '-smp', '2',
            '-accel', 'kvm', '-kernel', sys.argv[1], '-initrd', 'boot.gz', '-append',
            f'console=ttyS0 panic=-1 quiet rdinit=/init mode={mode} pack_case={pack_case}',
            '-drive', 'file=member.raw,format=raw,if=none,id=member,cache=none',
            '-device', 'virtio-blk-pci,drive=member,serial=tidefs-pack-live',
            '-drive', 'file=backing.raw,format=raw,if=none,id=backing,cache=none'] + backing + extra,
            stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
    return vm, name

vm, file = start('write')
try:
    deadline = time.monotonic() + 180
    while vm.poll() is None and time.monotonic() < deadline:
        log = file.read_text(errors='replace')
        if pack_case.endswith('-cut') and f'PACK-RETIRE-CUT {pack_case}\n' in log:
            assert 'PACK-LIVE-EXIT' not in log and 'PACK-LIVE-STATUS' in log
            vm.kill()
            assert vm.wait(10) == -9
            print(f'Killed guest at verified {pack_case} directory barrier', flush=True)
            break
        selector = {'coalesce-before': 'before-first-selector', 'coalesce-after': 'first-selector-synced',
                    'shared-before': 'before-first-selector', 'shared-after': 'first-selector-synced',
                    'shared-wide-before': 'before-first-selector', 'shared-wide-after': 'first-selector-synced',
                    'shared-overlap-before': 'before-first-selector', 'shared-overlap-after': 'first-selector-synced',
                    'coalesce-pressure-before': 'before-first-selector', 'coalesce-pressure-after': 'first-selector-synced',
                    'coalesce-quota-before': 'before-first-selector', 'coalesce-quota-after': 'first-selector-synced',
                    'subset-before': 'before-first-selector', 'subset-after': 'first-selector-synced',
                    'output-subset-before': 'before-first-selector',
                    'output-subset-after': 'first-selector-synced',
                    'sparse-before': 'before-first-selector', 'sparse-after': 'first-selector-synced'}.get(pack_case)
        # QEMU can append a marker in several writes. Check only a complete
        # line, including its arguments, before cutting the guest.
        boundary = re.search(r'(?m)^M2:named-pack-([^\n]*)\n', log) if selector else None
        if boundary:
            if not re.fullmatch(rf'{selector} offset=\d+ generation=\d+', boundary[1]):
                raise RuntimeError(f'unexpected selector boundary: {boundary[0]}')
            assert 'PACK-LIVE-EXIT' not in log and 'PACK-LIVE-STATUS' in log
            vm.kill()
            assert vm.wait(10) == -9
            print(f'Killed guest at verified {selector}', flush=True)
            break
        if 'PACK-PRESSURE-CUT-REFUSED' in log:
            raise RuntimeError(log[-6000:])
        if barrier_case and 'PACK-BARRIER-DISABLED-ACCEPTED' in log:
            raise RuntimeError('stock CLI selected a pack with no flush on the accepting mount')
        if m := re.search(r'(?m)^PACK-LIVE-CUT diskseq=(\d+)$', log):
            assert not pack_case.endswith('-cut') and not selector and 'PACK-LIVE-EXIT' not in log
            if pack_case in ('retirement', 'large-root', 'raw-key-budget', 'pack-range-budget'):
                assert re.search(r'PACK-REUSE before=\d+ freed=\d+ after=\d+', log)
            if pack_case == 'pack-range-budget':
                assert 'PACK-RANGE-KEYS-READY blocks=1088 packs=17' in log
                assert 'PACK-RANGE-KEYS-PRESERVED' in log
            if pack_case == 'sparse-move':
                assert re.search(r'PACK-SPARSE-MOVE bytes=8192 before=\d+ after=\d+', log)
            if pack_case in ('shared-slice', 'shared-wide', 'shared-overlap'):
                assert 'PACK-SHARED-REUSE before=' in log
            if pack_case == 'retirement-over-budget':
                assert 'PACK-RETIRE-OVER-BUDGET' in log
            if pack_case in ('subset', 'output-subset'):
                assert re.search(r'PACK-SUBSET-REUSE before=\d+ freed=\d+ after=\d+', log)
            if pack_case in ('self-backing', 'stacked-backing', 'loop-backing', 'btrfs-backing', 'btrfs-loop-backing'):
                assert 'PACK-SELF-BACKING-REFUSED' in log
            if pack_case == 'sibling-backing':
                assert re.search(r'PACK-SIBLING-BACKING-REFUSED diskseq=\d+', log)
            if pack_case == 'iscsi-backing':
                assert re.search(r'PACK-ISCSI-BACKING-REFUSED diskseq=\d+', log)
            if pack_case == 'dm-snapshot-backing':
                assert re.search(r'PACK-DM-SNAPSHOT-(?:REFUSED|VOLATILE-SELECTED) diskseq=\d+', log)
            if pack_case in volatile_leaves:
                leaf = volatile_leaves[pack_case]
                assert re.search(rf'(?m)^PACK-VOLATILE-STACK /dev/dm-\d+ diskseq={m[1]} leaf={leaf}$', log)
                assert re.search(r'PACK-VOLATILE-(?:BACKING-REFUSED diskseq=\d+|SELECTED-ON-RAM)', log)
            if barrier_case:
                assert f'PACK-BARRIER-CONFIGURE-REFUSED diskseq={m[1]}' in log
                assert f'PACK-BARRIER-MOVE-REFUSED diskseq={m[1]}' in log
                assert re.search(r'PACK-BACKING-REQUESTS [1-9]\d* flags-with-F [1-9]\d*', log)
            if pack_case == 'nbd-backing':
                assert re.search(r'PACK-NBD-BACKING-REFUSED diskseq=\d+', log)
            if pack_case in ('ext4-self-journal', 'ext4-loop-journal'):
                assert 'PACK-EXT4-JOURNAL-OVERRIDE' in log and 'PACK-EXT4-JOURNAL-REFUSED' in log
            if pack_case == 'ext4-loop-journal':
                assert 'PACK-EXT4-LOOP-JOURNAL' in log
            if pack_case in ('xfs-self-log', 'xfs-loop-log'):
                assert 'PACK-XFS-LOG-REFUSED' in log
            if pack_case == 'f2fs-loop-backing':
                assert 'PACK-F2FS-LOOP-REFUSED' in log
            if pack_case == 'xfs-independent-log':
                assert 'PACK-XFS-LOG-INDEPENDENT' in log
            if pack_case == 'ext4-independent-journal':
                assert 'PACK-EXT4-JOURNAL-INDEPENDENT' in log
            if pack_case == 'stacked-backing':
                assert 'PACK-STACKED-MOUNT' in log
            if pack_case in ('loop-backing', 'btrfs-loop-backing'):
                assert 'PACK-LOOP-MOUNT' in log
            if pack_case in ('btrfs-backing', 'btrfs-loop-backing'):
                assert 'PACK-BTRFS-MOUNT' in log
            if pack_case in ('coalesce-pressure', 'coalesce-quota'):
                assert re.search(r'PACK-PRESSURE-REUSE before=\d+ freed=\d+ after=\d+', log)
            if pack_case == 'coalesce-single-fit':
                assert re.search(r'PACK-SINGLE-FIT before=\d+ compacted=\d+ freed=\d+ after=\d+', log)
            if pack_case == 'distinct-over-limit':
                assert 'PACK-DISTINCT-LIMIT' in log
            if pack_case == 'seal-before-name':
                assert log.count('PACK-SEAL-ETXTBSY') == 1
                assert 'PACK-SEAL-LIVE-RETRY-OK' in log
                assert 'PACK-SEAL-LEGACY-RETRY-OK' in log
            if pack_case == 'unbound':
                assert 'PACK-UNBOUND-REFUSALS-OK' in log
                assert re.search(r'PACK-UNBOUND-REUSE before=\d+ freed=\d+ after=\d+', log)
            if pack_case == 'coalesce-late':
                assert re.search(r'PACK-COALESCE-LATE-RECOVERED turn=\d+', log)
            if pack_case in ('coalesce', 'coalesce-late'):
                assert re.search(r'PACK-COALESCE before=\d+ freed=\d+ after=\d+', log)
                assert len(re.findall(r'PACK-COALESCE-CHURN cycle=\d+', log)) == 3
            vm.kill()
            assert vm.wait(10) == -9
            print(f'Killed guest with original descriptor open at diskseq {m[1]}', flush=True)
            break
        time.sleep(0.1)
    else:
        raise RuntimeError(file.read_text(errors='replace')[-6000:])
finally:
    if vm.poll() is None:
        vm.kill(); vm.wait(10)
if pack_case in ('large-root', 'retirement-over-budget'):
    # Inspect the settled raw selector after the write guest is dead, before
    # any cold owner can replace it. The fixture's partition starts at 1 MiB.
    with open('member.raw', 'rb') as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as media:
        partition = 1 << 20
        selectors = [media[partition + x:partition + x + RAW_CHOICE_BYTES] for x in (282624, 286720, 290816)]
        assert selectors[0] == selectors[1] == selectors[2]
        birth = int.from_bytes(selectors[0][8:16], 'little')
        sizes = []
        pos = partition
        while (pos := media.find(b'TFSPOOL1', pos)) != -1:
            header = media[pos - 96:pos]
            pos += 8
            if header[:8] == b'VLOSREC1' and int.from_bytes(header[16:24], 'little') + 1 == birth:
                assert header[15] == 0  # plain canonical frame
                sizes.append(int.from_bytes(header[24:32], 'little'))
        assert len(sizes) == 1, (birth, sizes)
        size = sizes[0]
        if pack_case == 'large-root':
            assert 64 * 1024 < size < 128 * 1024, size
        else:
            assert size > 128 * 1024, size
        print(f'PACK-SELECTED-ROOT bytes={size} receipt_birth={birth}', flush=True)
vm, file = start('cold')
try:
    # The volatile scans read the entire 256 MiB member twice and copy
    # the 128 MiB filesystem before checking the recovered images. Retain
    # the separate, short guest deadline on the refused attach itself.
    cold_timeout = 300 if pack_case in volatile_leaves else 180 if pack_case == 'cold-nbd-backing' else 90
    rc = vm.wait(cold_timeout)
    log = file.read_text(errors='replace').splitlines()
    assert rc == 0 and log.count('PACK-LIVE-COLD-OK') == 1 and log.count('PACK-LIVE-EXIT 0') == 1, '\n'.join(log[-60:])
    if pack_case == 'sibling-backing':
        assert log.count('PACK-SIBLING-COLD-OK') == 1
    if pack_case == 'dm-snapshot-backing':
        assert log.count('PACK-COLD-DM-SNAPSHOT-REFUSED') == 1
    if pack_case in volatile_leaves:
        assert log.count('PACK-COLD-VOLATILE-BACKING-REFUSED') == 1
    elif barrier_case:
        assert log.count('PACK-COLD-BARRIER-REFUSED') == 1
    elif pack_case == 'cold-custody':
        assert log.count('PACK-COLD-CUSTODY-REFUSED') == 1
    elif pack_case == 'cold-nbd-backing':
        assert log.count('PACK-COLD-NBD-BACKING-REFUSED') == 1
    elif pack_case == 'iscsi-backing':
        assert log.count('PACK-ISCSI-COLD-OK') == 1
    elif pack_case == 'nbd-backing':
        assert log.count('PACK-NBD-COLD-OK') == 1
    elif pack_case in ('coalesce', 'coalesce-late'):
        assert 'PACK-COALESCE-COLD-OK' in log
    elif pack_case in ('coalesce-before', 'coalesce-after', 'shared-before', 'shared-after', 'shared-wide-before', 'shared-wide-after', 'shared-overlap-before', 'shared-overlap-after', 'coalesce-pressure-before', 'coalesce-pressure-after', 'coalesce-quota-before', 'coalesce-quota-after', 'subset-before', 'subset-after', 'output-subset-before', 'output-subset-after'):
        assert f'PACK-COALESCE-CUT-RECOVERED {pack_case}' in log
    elif pack_case in ('shared-slice', 'shared-wide', 'shared-overlap'):
        assert 'PACK-SHARED-COLD-OK' in log
    elif pack_case == 'retirement-over-budget':
        assert 'PACK-RETIRE-OVER-BUDGET-COLD' in log
    elif pack_case in ('subset', 'output-subset'):
        assert 'PACK-SUBSET-COLD-OK' in log
    elif pack_case in ('coalesce-pressure', 'coalesce-quota'):
        assert 'PACK-PRESSURE-COLD' in log
    elif pack_case == 'coalesce-single-fit':
        assert 'PACK-SINGLE-FIT-COLD' in log
    elif pack_case == 'distinct-over-limit':
        assert 'PACK-DISTINCT-COLD-OK' in log
    elif pack_case == 'seal-before-name':
        assert 'PACK-SEAL-COLD-OK' in log
    elif pack_case == 'unbound':
        assert 'PACK-UNBOUND-COLD-OK' in log
    elif pack_case in ('sparse-move', 'sparse-before', 'sparse-after'):
        assert f'PACK-SPARSE-COLD {pack_case}' in log
    elif pack_case not in ('placement', 'volatile-backing', 'dm-snapshot-backing', 'self-backing', 'stacked-backing', 'loop-backing', 'btrfs-backing',
                           'btrfs-loop-backing', 'ext4-self-journal', 'ext4-loop-journal', 'ext4-independent-journal', 'xfs-self-log', 'xfs-loop-log', 'xfs-independent-log', 'f2fs-loop-backing', 'sibling-backing'):
        assert any(line.startswith(f'PACK-RETIRE-RECOVERED {pack_case} ') for line in log)
    print('Exact cold live and snapshot images; retired instance refused', flush=True)
finally:
    if vm.poll() is None:
        vm.kill(); vm.wait(10)
