# Scoped durability on disposable raw mirror members

This diagnostic tests whether two ordered durability stages can avoid
separate backing flushes. It is not a TideFS publication path, a
filesystem or format test, or a disk power-loss test. See the [serial
budget](../../docs/design/transaction-writeback.md#check-scoped-durability-on-the-raw-backing).

Run on an authorized disposable x86-64 KVM guest, using private executable
tmpfs for `TMPDIR` and the output parent. The output must not exist. The
runner creates its own raw images, provides no NIC to the nested guests,
and will not accept a host block device. The guest verifies the two
scratch device serials and sizes before writing. It requires the pinned
Ubuntu `7.0.0-44-generic` kernel and its matching NVMe modules, static
BusyBox, QEMU, `strace`, Python, a C compiler, cpio, gzip and zstd.

```sh
python3 -IB validation/raw-mirror-durability/run.py \
    /boot/vmlinuz-7.0.0-44-generic /usr/bin/busybox "$OUTPUT" --profile trace
```

Each operation writes an aligned 8 KiB body and 4 KiB witness on both
members. It joins those completions before writing two disjoint 4 KiB
choice locations in sequence on each member. The explicit-sync arm also
joins both device syncs at each boundary. The scoped arm requests
`RWF_DSYNC` on every asynchronous write. Both arms check completion
identity and length. After the last completion, with both members still
open, the runner kills the nested QEMU process. A separate boot reads
and matches every most-recent range across the two members. No successful
VM readback is evidence of physical persistence.

For NVMe, the trace records guest block issue and completion, FUA in
NVMe commands, and whether QEMU carried that requirement into its block
backend. It also checks for backing-file sync syscalls. This distinguishes
three cases: a fast completion that dropped FUA, one that emulates FUA
with a backing sync, and scoped durability with neither problem. The
first two do not establish cheaper durable I/O. Virtio-blk serves as a
control for Linux flush handling without native FUA. The short traced
arms are not a performance comparator.

If the trace qualifies, `--profile timing --checked-trace "$OUTPUT"` on the
same setup uses another output directory and alternating pairs without
tracing. The resulting stage budget is only a screen: it has no ublk
transport, inline exact readback, mixed workflow, selector recovery or
fold. Do not select a production path based on this fixture alone.

## December 17, 2026: the emulated stack does not qualify

On the pinned kernel and Ubuntu QEMU 8.2.2 (`1:8.2.2+ds-0ubuntu1.20`),
each arm performed 32 operations and recovered all 256 written ranges
after killing and restarting QEMU. The table counts requests per member.

| Transport and method | Guest writes | Guest FUA writes | Guest flushes | QEMU backing FUA writes | Backing syncs |
| --- | ---: | ---: | ---: | ---: | ---: |
| virtio-blk, explicit sync | 128 | 0 | 64 | not measured | not measured |
| virtio-blk, scoped | 128 | 0 | 96 | not measured | not measured |
| NVMe, explicit sync | 128 | 0 | 64 | 0 | 64 |
| NVMe, scoped | 128 | 128 | 0 | 0 | 0 |

For virtio-blk the scoped mode issues more flushes, not fewer. For
NVMe the guest driver does use scoped durability: all 256 NVMe write
commands set FUA. But the QEMU backend saw 256 writes with flags `0x0`
and no sync in the scoped arm. Its explicit-sync control recorded 128
NVMe flush commands and 128 successful backing-file syncs. The scope
was lost between the emulated NVMe controller and its backing layer.
Matching bytes on the still-powered host do not make those guarantees
equal. The timing preflight refused before starting a VM. These traces
provide no reason to remove either existing barrier or to rank devices
on latency. A native device still needs end-to-end durability evidence.

Trace checks SHA-256:
`718d8efadbaf39bd0dc1b398e87bd956f0bed9e2900db975404af349e61edab9`.
Timing refusal log SHA-256:
`e74a55776743693e4e15e7a35ff3e01463cfb53a01e024d89e5afbadd38cac9c`.
