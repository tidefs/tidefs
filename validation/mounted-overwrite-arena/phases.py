# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Summarize the diagnostic branch's single-writer trace, not benchmark scores."""

import math
import statistics

NAMES = (
    "write_ingress", "placement_begin", "placement_digest", "placement_sealed",
    "placement_posted", "host_packet", "host_custody", "host_admitted", "host_start",
    "host_reopened", "host_label", "host_body_read", "host_body_digest", "host_done", "host_reply",
    "placement_collected", "publish_submit", "publish_start", "publish_predecessor",
    "publish_staged", "witness_sync", "witness_synced", "publish_readback",
    "publish_verified", "normal_sync", "normal_synced", "publish_sealed",
    "write_reply", "fsync_start", "fsync_reply",
)
ANONYMOUS = frozenset(("write_ingress", "witness_sync", "witness_synced", "normal_sync",
                       "normal_synced", "fsync_start", "fsync_reply"))


def phases(log, window, count):
    log.seek(0)
    observed = []
    for line in log:
        if line.startswith(b"ARENA_PHASE "):
            _, ns, birth, name = line.decode().split()
            if window[0] <= int(ns) <= window[1]:
                observed.append((int(ns), int(birth), name))
    observed.sort()
    assert len(observed) == len(NAMES) * count, (len(observed), count)
    columns = {}
    seen = set()
    for start in range(0, len(observed), len(NAMES)):
        transaction = observed[start:start + len(NAMES)]
        stamps = {name: ns for ns, _, name in transaction}
        births = {birth for _, birth, name in transaction if name not in ANONYMOUS}
        assert len(births) == 1 and not births.intersection(seen) and 0 not in births
        assert all(birth == 0 for _, birth, name in transaction if name in ANONYMOUS)
        seen.update(births)
        assert set(stamps) == set(NAMES)
        for left, right in zip(NAMES, NAMES[1:]):
            value = (stamps[right] - stamps[left]) / 1000
            # The WRITE worker can admit a packet before sendmsg returns.
            assert value >= 0 or (left, right) == ("placement_posted", "host_packet")
            columns.setdefault(f"{left}:{right}", []).append(value)
        for label, left, right in (
            ("write", "write_ingress", "write_reply"),
            ("publisher", "publish_start", "publish_sealed"),
            ("host_roundtrip", "placement_sealed", "placement_collected"),
            ("peer_to_packet", "placement_sealed", "host_packet"),
            ("host_execution", "host_start", "host_done"),
            ("host_delivery", "host_done", "placement_collected"),
        ):
            columns.setdefault(label, []).append((stamps[right] - stamps[left]) / 1000)
        columns.setdefault("barriers", []).append(sum((stamps[end] - stamps[begin]) / 1000 for begin, end in (
            ("witness_sync", "witness_synced"), ("normal_sync", "normal_synced"))))
    return {name: [round(statistics.median(values), 2), round(sorted(values)[math.ceil(.95 * count) - 1], 2)]
            for name, values in columns.items()}
