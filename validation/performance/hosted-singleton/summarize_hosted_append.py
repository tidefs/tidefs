#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join serial hosted append readback to ordinary FUSE WRITE and FSYNC replies."""

import argparse
import json
from pathlib import Path

from summarize_trace import bounds, load, occupied, summary

# One 64 KiB logical write plus its receipt and framing. The pinned
# provider verifies it with 16 KiB reads and a final partial read.
BODY_IO = [(4, 66393, 66393), (6, 0, 0)] + [(3, 16384, 16384)] * 4 + [(3, 857, 857)]


def correlate(path):
    app = json.loads((path / 'app.json').read_text())
    start, end = app['window']
    owner = load(path / 'owner.bin')
    provider = [e for e in load(path / 'provider.bin') if start <= e[0] and e[1] <= end]
    requests = [e for e in owner if e[7] == 1 and e[8] in (16, 20)]
    replies = {e[2]: e for e in owner if e[7] == 2 and e[2]}
    member_syncs = [(e[0], e[1]) for e in owner if e[7] in (5, 6) and e[6] == 0]

    files = app['files']
    if len(files) != 16 or len({file['inode'] for file in files}) != len(files):
        raise ValueError(f'{path}: expected one operation per distinct file')
    if len(provider) != len(files) * len(BODY_IO):
        raise ValueError(f'{path}: provider did not perform exactly one append per file')

    def exchange(file, opcode, stage):
        begin, end = file['stages'][stage]
        [request] = [e for e in requests
                     if e[3] == file['inode'] and e[8] == opcode and begin <= e[1] <= end]
        reply = replies[request[2]]
        if reply[6] != 0 or not request[1] <= reply[0] <= end:
            raise ValueError(f'{path}: failed or unpaired FUSE reply {request[2]}')
        return request[1], reply[0]

    calls = [(exchange(file, 16, 1), exchange(file, 20, 2)) for file in files]
    calls.sort(key=lambda pair: pair[0][1])
    windows = []
    preceding_reply = start
    for idx, ((write_in, write_reply), (sync_in, sync_reply)) in enumerate(calls):
        media = provider[idx * len(BODY_IO):(idx + 1) * len(BODY_IO)]
        readback = media[-1][1]
        if ([(e[7], e[5], e[6]) for e in media] != BODY_IO
                or any(first[1] > second[0] for first, second in zip(media, media[1:]))
                or not max(preceding_reply, write_in) <= media[0][0] <= readback
                <= write_reply <= sync_in <= sync_reply):
            raise ValueError(f'{path}: provider operations do not match serial WRITE reply order')
        windows.append({
            'readback_to_write_reply': write_reply - readback,
            'write_reply_to_fsync_ingress': sync_in - write_reply,
            'fsync_ingress_to_reply': sync_reply - sync_in,
            'readback_to_fsync_reply': sync_reply - readback,
            'owner_sync_overlap_fsync': occupied(bounds(member_syncs, sync_in, sync_reply)),
        })
        preceding_reply = write_reply
    return {'row': path.name, 'files': len(windows),
            'intervals': {key: summary([item[key] for item in windows]) for key in windows[0]}}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('rows', type=Path, nargs='+')
    for path in parser.parse_args().rows:
        print(json.dumps(correlate(path)))
