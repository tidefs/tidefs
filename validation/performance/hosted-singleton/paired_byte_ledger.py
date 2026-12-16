# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read-only census for this genesis-span fixture, not a recovery decoder."""
from collections import Counter
from dataclasses import dataclass
import os
import struct

# raw_receipt_wire, raw_span_wire and record_wire on the pinned carrier.
SPAN_OFFSETS = (274432, 278528)
CHOICE_OFFSETS = (282624, 286720, 290816)
DATA_START = 294912
HEADER = 96
FRAMING = HEADER + 16 + 112
MAX_SCAN = 8 << 20


@dataclass(frozen=True)
class Record:
    offset: int
    sequence: int
    key: bytes
    kind: int
    flags: int
    payload_len: int
    prefix: bytes

    @property
    def end(self):
        return self.offset + self.payload_len + FRAMING


def inspect(member, start=DATA_START):
    with member.open('rb', buffering=0) as disk:
        def read(at, n):
            value = os.pread(disk.fileno(), n, at)
            assert len(value) == n, (at, n)
            return value

        spans = [read(at, 88) for at in SPAN_OFFSETS]
        assert spans[0] == spans[1] and spans[0][:56] == b'TFRAWSEL' + struct.pack('<Q', 1) + bytes(40)
        choices = [read(at, 216) for at in CHOICE_OFFSETS]
        assert choices[0] == choices[1] == choices[2] and choices[0][48:184] == bytes(136)
        generation, selected = struct.unpack_from('<QQ', choices[0])
        assert generation and selected
        records = []
        at = start
        while at - start < MAX_SCAN:
            head = read(at, HEADER)
            if head == bytes(HEADER):
                return records, at, generation, selected
            assert head[:8] == b'VLOSREC1', (at, head[:8])
            version, kind, size, codec, flags, sequence, length = struct.unpack_from('<HHHBBQQ', head, 8)
            assert version == 3 and size == HEADER and codec == 0 and kind in (1, 2, 3), (at, head[:32])
            assert length <= MAX_SCAN and at + length + FRAMING - start <= MAX_SCAN
            assert not records or sequence == records[-1].sequence + 1, (at, sequence)
            end = at + HEADER + length
            assert read(end, 8) == b'VLOSEND2' and read(end + 16, 8) == b'VLOSINT4', (at, length)
            records.append(Record(at, sequence, head[56:88], kind, flags, length,
                                  read(at + HEADER, min(length, 44))))
            at += length + FRAMING
        raise AssertionError('raw fixture did not end in a bounded zero guard')


def summarize(before, after, fused, edits, active_member_bytes):
    previous, start, generation, selected = before
    new, end, next_generation, next_selected = after
    assert previous and new and new[0].offset == start
    assert previous[-1].sequence + 1 == new[0].sequence
    assert next_generation - generation == len(fused), (generation, next_generation, fused)
    bill = Counter()
    count = Counter()
    objects = {}
    selected_groups = []
    canon = []
    renewal = []
    prefix_end = start
    for record in new:
        assert record.kind == 1, (record.sequence, record.kind)
        payload = record.prefix
        tag = payload[:8]
        if tag in (b'TFSPRC1\0', b'TFSPRC2\0', b'TFSPRC3\0'):
            target = payload[8:40]
            assert target in objects, (record.sequence, target.hex())
            label = 'placement_receipt'
            if record.flags == 2:
                assert objects[target] == 'pool_root'
                label = 'canonical_receipt'
                canon.append(record.sequence)
                selected_groups.append(record.end - prefix_end)
                prefix_end = record.end
            else:
                assert record.flags == 0
        else:
            assert record.flags == 0
            if tag == b'VFSCHNK1':
                codec, inode, data_version, chunk, size = struct.unpack_from('<HQQQQ', payload, 10)
                assert codec == 0 and inode and data_version and chunk == 1 and size == 128 << 10
                assert record.payload_len == 44 + size
                label = 'replacement_chunk'
            elif tag in (b'VFSCMAN1', b'VFSCMAN2'):
                label = 'file_mapping'
            elif tag == b'VFSEMAP1':
                label = 'file_extent_map'
            elif tag in (b'VLFSPLAN', b'VLFSMPG1'):
                label = 'transaction_manifest'
            elif tag in (b'VFSROOT1', b'VLFSHEAD', b'VFSRATH1'):
                label = 'filesystem_root'
            elif tag in (b'VFSINOD1', b'VFSIPAGE', b'VFSDIRS1', b'VFSDPAGE'):
                label = 'inode_or_directory'
            elif tag[:4] in (b'RCLF', b'RCRL', b'RCRP') or tag == b'VLFSRQI1':
                label = 'reclaim'
            elif tag == b'TFSPOOL1':
                label = 'pool_root'
            elif tag == b'TFSPGH1\0':
                label = 'receipt_high_water'
                renewal.append(record.payload_len + FRAMING)
            else:
                label = 'unclassified'
            objects[record.key] = label
        count[label] += 1
        bill[label] += record.payload_len + FRAMING
    assert count['replacement_chunk'] == count['file_mapping'] == edits, count
    assert count['canonical_receipt'] == len(fused) and canon[-1] == next_selected
    assert canon[0] > selected and new[-1].sequence == next_selected and prefix_end == end
    assert sum(bill.values()) == end - start
    assert sum(renewal) == sum(row['marker'] for row in fused), (renewal, fused)
    assert selected_groups == [row['append'] + row['marker'] for row in fused], (selected_groups, fused)
    choice_bytes = 3 * 216 * len(fused)
    prefix_guards = HEADER * len(fused)
    # The marker append flushes its own guard before the first fused prefix.
    renewal_guards = HEADER * len(renewal)
    issued = end - start + choice_bytes + prefix_guards + renewal_guards
    assert active_member_bytes >= issued, (active_member_bytes, issued)
    return dict(records=count, bytes=bill, frontier_growth=end - start,
                payload_body=edits * (128 << 10), caller_edit_bytes=edits * 4096,
                checkpoint_growth=selected_groups, witness_and_normal_bytes=choice_bytes,
                prefix_guard_bytes=prefix_guards, renewal_guard_bytes=renewal_guards,
                unattributed_loop_bytes=active_member_bytes - issued)
