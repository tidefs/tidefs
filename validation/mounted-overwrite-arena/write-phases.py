#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join compact owner and WRITE broker observations, not storage receipts."""

import statistics
import struct

BROKER = struct.Struct("<16s16s17Q")
OWNER = struct.Struct("<16Q")


def broker_rows(path):
    return list(BROKER.iter_unpack(path.read_bytes()))


def summarize(owner_rows, broker, ids, percentile):
    pool, member = (bytes.fromhex(value) for value in ids[:2])
    by_ticket = {}
    for row in broker:
        key = row[:7]
        if row[13] == 1:
            assert key not in by_ticket, "duplicate broker completion"
            by_ticket[key] = row
    groups = {name: [] for name in ("all", "alpha", "beta")}
    for row in owner_rows:
        _, ino, size, submit, ready, _, _, _, pid, serial, epoch, birth, grain, reserve, send, posted = row
        observed = by_ticket.pop((pool, member, pid, serial, epoch, birth, grain))
        width, receive, admitted, begin, end, response, status = observed[7:14]
        assert serial == birth and width == size // (1 << 17) and status == 1
        # The receiver can run before sendmsg returns. Use pre-submit and
        # pre-receive for the inclusive socket interval; don't subtract two
        # independently scheduled syscall returns.
        assert submit <= reserve <= send <= receive <= admitted <= begin <= end <= response <= ready
        assert send <= posted <= ready
        stages = dict(reserve_and_hash=reserve-submit, custody_and_buffer=send-reserve,
                      socket_to_receive=receive-send, broker_admission=admitted-receive,
                      worker_queue=begin-admitted, worker_execute=end-begin,
                      broker_response=response-end, owner_receipt=ready-response,
                      submit_to_ready=ready-submit, owner_socket_call=posted-send)
        if any(observed[14:]):
            record_open, locked, decoded, scope_read, matched = observed[14:]
            assert receive <= record_open <= locked <= decoded <= scope_read <= matched <= admitted
            stages.update(packet_decode=record_open-receive, record_open_and_lock=locked-record_open,
                          record_read_and_decode=decoded-locked, own_scope=scope_read-decoded,
                          owner_start_and_match=matched-scope_read, credit_and_slot=admitted-matched)
            assert sum(stages[k] for k in ("packet_decode", "record_open_and_lock", "record_read_and_decode",
                                          "own_scope", "owner_start_and_match", "credit_and_slot")) == stages["broker_admission"]
        for name in ("all", "alpha" if ino == 2 else "beta"):
            groups[name].append(stages)
    return {name: {stage: dict(median_ms=round(statistics.median(values) / 1e6, 5), p95_ms=percentile(values))
                   for stage, values in ((stage, [row[stage] for row in group]) for stage in group[0])}
            | {"count": len(group)} for name, group in groups.items()}
