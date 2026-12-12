#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Validate complete mounted read batches and join diagnostic request spans."""

import argparse
from collections import defaultdict
import json
from math import ceil
from pathlib import Path
from statistics import median


def summarize(root):
    groups = defaultdict(list)
    totals = defaultdict(list)
    trace = set()
    for line in (root / 'rows.jsonl').read_text().splitlines():
        row = json.loads(line)
        clients, preopen, trial = (row[key] for key in ('clients', 'preopen', 'round'))
        assert clients in (2, 4) and row['workers'] == row['read_slots'] == clients
        assert row['mode'] == 'hosted-unit' and row['mapped'] and row['published_views']
        assert row['phases'] and not row['trace'] and not row['hold_owner']
        assert row['first_read'] == dict(exact_reads=16, eagain_reads=0), row
        assert row['verified_bytes'] == (16 << 20) and row['witnesses'] == 16
        assert row['data_sha256'] == '77c5cb04419a42275ff9c0eca3eefd3a66617ae4645dcbdae10f5662c4ad3835'
        case = (clients, preopen, trial)
        assert case not in trace
        trace.add(case)
        marks = {'depth_owner': {}, 'depth_worker': {}}
        for entry in (root / f'c{clients}-p{int(preopen)}-r{trial}.phases').read_text().splitlines():
            tag, phase, key, *rest = entry.split()
            assert tag == 'QA_DIRECT' and phase in marks and key not in marks[phase]
            marks[phase][key] = tuple(map(int, rest))
        owners, workers = marks.values()
        assert owners.keys() == workers.keys() and len(owners) == 16, marks
        assert len({point[0] for point in owners.values()}) == 16
        for key, owner in owners.items():
            _, entered, wire, connected, sending, sent, collection, checked, replying, replied = owner
            received, copying, sealed, terminal = workers[key]
            assert list(owner[1:]) == sorted(owner[1:]) and sending <= received <= copying <= sealed <= terminal <= checked
            # recvmsg can finish before sendmsg returns. Likewise the owner
            # can enter poll just before the worker begins the status send.
            # Split the timeline at the sending boundary to avoid counting
            # overlapping time twice. The status+collect span includes the
            # status send syscall and is not pure scheduler delay.
            collecting = max(terminal, collection)
            spans = dict(prepare=wire-entered, connect=connected-wire, output=sending-connected,
                         send_return=sent-sending, handoff=received-sending, validate=copying-received,
                         splice_seal=sealed-copying, retire=terminal-sealed, status_wait=collecting-terminal,
                         collect_verify=checked-collecting, recheck=replying-checked,
                         fuse_reply=replied-replying, total=replied-entered)
            for name, duration in spans.items():
                groups[clients, preopen, name].append(duration / 1000)
            totals[clients, preopen, trial].append(spans['total'] / 1000)
    assert trace == {(n, p, r) for n in (2, 4) for p in (False, True) for r in range(1, 7)}
    print('clients preopen span median_us p95_us')
    for (clients, preopen, name), values in sorted(groups.items()):
        assert len(values) == 96
        print(clients, preopen, name, f'{median(values):.1f}', f'{sorted(values)[ceil(.95 * len(values)) - 1]:.1f}')
    for preopen in (False, True):
        ratios = [median(totals[4, preopen, r]) / median(totals[2, preopen, r]) for r in range(1, 7)]
        print(preopen, 'paired total median ratio', f'{median(ratios):.2f}', 'higher', sum(r > 1 for r in ratios))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('evidence', type=Path)
    summarize(parser.parse_args().evidence)
