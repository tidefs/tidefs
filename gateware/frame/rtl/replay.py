# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the RTL against the Rust verifier's circuit_vectors replay examples."""
import itertools
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from build import build

HERE = Path(__file__).resolve().parent
# Parse numeric inputs and verdict only; never splice external text into RTL.
ROW = re.compile(r'Example (\w+) : replay \(Ref ([^)]+)\) (\d+) (0x[0-9a-f]+) (true|false) \[(.*?)\] = (\d+)%nat\.')


def sv(width, number):
    if not 0 <= number < 1 << width:
        raise ValueError(f'{number} does not fit {width} bits')
    return f"{width}'h{number:x}"


def frame(out, fields, size, actual, done, words, code):
    kind, length, obj, version, ordinal, dataset, expected = fields
    header = (b'TIDEFRM\0' + (1).to_bytes(2, 'little') + kind.to_bytes(2, 'little') +
              length.to_bytes(4, 'little') + obj.to_bytes(16, 'little') +
              version.to_bytes(8, 'little') + ordinal.to_bytes(8, 'little') + dataset.to_bytes(16, 'little'))
    ports = ('kind_id', 'payload_len', 'object_id', 'version_id', 'ordinal_id', 'dataset_id',
             'expected_hash', 'received', 'actual_hash', 'hash_done')
    for port, width, value in zip(ports, (16,32,128,64,64,128,256,32,256,1), (*fields, size, 0, done)):
        print(f'{port} = {sv(width,value)};', file=out)
    print('seen_header = 0; seen_padding = 0;', file=out)
    h = p = False
    # The outer framer supplies size; this checker addresses exactly 128 beats.
    for i, word in enumerate(words[:128]):
        data = word.to_bytes(32, 'little')
        if i < 2:
            h |= data != header[32*i:32*i+32]
        # For an invalid length the standalone lane adder wraps at 32 bits;
        # the terminal payload-length guard must still reject such a frame.
        stop = (64 + length) % 2**32
        p |= any(byte and 32*i+j >= stop for j,byte in enumerate(data))
        print(f'sample({i},{sv(256,word)},{int(h)},{int(p)});', file=out)
    if size == 4096:
        print(f'hash_frame({sv(256,actual)});', file=out)
    print(f'finish_case({sv(3,code)});', file=out)


def dram_cases(out, name, fields, size, words, code):
    layout = (16, 32, 128, 64, 64, 128, 256)
    pins = [sv(width, value) for width, value in zip(layout, fields, strict=True)]
    print('expected={' + ','.join(reversed(pins)) + '};', file=out)
    for i, word in enumerate(words[:128]):
        print(f'words[{i}]={sv(256, word)};', file=out)
    print(f'exercise({size}, {code}, NORMAL);', file=out)
    if name != 'payload_4032':
        return 1
    extra = [('DAMAGED', 5), ('EARLY_LAST', 1), ('CANCEL_STORE', 0),
             ('CANCEL_LOAD', 0), ('BURST', 0)]
    for scenario, expected in extra:
        print(f'exercise(4096, {expected}, {scenario});', file=out)
    return 1 + len(extra)


def run(vectors):
    names = set()
    full_frames = 0
    transactions = 0
    if vectors.splitlines()[-1:] != ['Definition frame_vectors_complete := true.']:
        raise ValueError('incomplete circuit_vectors output')
    with tempfile.TemporaryDirectory(prefix='tidefs-rtl-sim.') as tmp:
        work = Path(tmp)
        with (work/'cases.svh').open('w', encoding='ascii') as out, (work/'dram.svh').open('w') as dram:
            for line in vectors.splitlines():
                if not line.startswith('Example '):
                    continue
                m = ROW.fullmatch(line)
                if not m or m[1] in names:
                    raise ValueError('malformed or duplicate Rust replay case')
                names.add(m[1])
                fields = [int(x,0) for x in m[2].split()]
                words = [int(x,0) for x in m[6].split('; ')]
                size = int(m[3]); code = int(m[7])
                if len(words) != (size+31)//32:
                    raise ValueError('incomplete frame beats')
                # This lane computes its own digest, so skip the comparator's
                # two intentionally unavailable-hash vectors.
                if m[5] == 'true':
                    transactions += dram_cases(dram, m[1], fields, size, words, code)
                full_frames += size == 4096
                frame(out, fields, size, int(m[4],0), m[5]=='true', words, code)
            if not {'payload_4032','bad_first_padding','bad_last_padding','bad_expected_len_4294967295',
                    'wrong_digest_31','too_short','too_long','hash_not_finished'} <= names:
                raise ValueError('missing Rust replay families')
            # Every possible first padding lane, separately. A payload byte
            # immediately before the cut is legal; the next nonzero byte isn't.
            print('kind_id=1; received=4096; expected_hash=0; actual_hash=0; hash_done=1;',file=out)
            for lane in range(32):
                print(f'payload_len={32+lane}; seen_header=0; seen_padding=0;',file=out)
                idx, pos = divmod(95+lane,32)
                print(f'sample({idx},{sv(256,255<<(8*pos))},0,0);',file=out)
                print(f'sample(3,{sv(256,1<<(8*lane))},0,1); sample(4,0,0,1); finish_case(4);',file=out)
            # Terminal inputs are independent. Header mismatch and illegal kind
            # both report code 3; no lower-priority fault may mask either one.
            for size, length, kind, header, pad, pending, mismatch in itertools.product((0, 1), repeat=7):
                code = next((value for flag, value in ((size, 1), (length, 2), (kind or header, 3),
                            (pad, 4), (pending, 6), (mismatch, 5)) if flag), 0)
                print(f'received={4096-size}; payload_len={4032+length}; kind_id={3 if kind else 2}; '
                      f'seen_header={header}; seen_padding={pad}; hash_done={1-pending}; '
                      f'expected_hash=0; actual_hash={mismatch}; finish_case({code});', file=out)
        build('frame_hash', work/'hash.v')
        build('frame_check', work/'check.v')
        subprocess.run(['iverilog','-g2012','-Wall','-s','checker_test','-o','sim',
                        'check.v','hash.v',str(HERE/'tb.sv')], cwd=work, check=True)
        sim = subprocess.run(['vvp','sim'], cwd=work, text=True, stdout=subprocess.PIPE)
        output = sim.stdout
        if sim.returncode:
            sys.exit(output or f'vvp failed with status {sim.returncode}')
        if not re.search(rf'^PASSED {len(names)+32+128} frame-check cases, \d+ sampled beats$', output, re.M):
            raise ValueError('simulator did not finish all cases')
        if full_frames == 0 or f'PASSED {full_frames} complete frame hashes through clocked RTL' not in output.splitlines():
            raise ValueError('simulator did not hash every complete frame')
        print(output, end='')
        build('dram_frame', work/'dram.v')
        subprocess.run(['iverilog', '-g2012', '-Wall', '-s', 'dram_test', '-o', 'dram',
                        'dram.v', str(HERE/'dram_tb.sv')], cwd=work, check=True)
        sim = subprocess.run(['vvp', 'dram'], cwd=work, text=True, stdout=subprocess.PIPE)
        if not transactions or sim.returncode or f'PASSED {transactions} LiteDRAM transactions' not in sim.stdout.splitlines():
            sys.exit(sim.stdout or 'incomplete LiteDRAM replay')
        print(sim.stdout, end='')


if __name__ == '__main__':
    run(Path(sys.argv[1]).read_text(encoding='ascii'))
