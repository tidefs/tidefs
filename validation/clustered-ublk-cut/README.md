# Clustered ublk: all-voter machine cut

This gate consumes the installed `tidefsctl` with the `full` feature. Three
separate Linux VMs each own one canonical Pool member and a journal. A fourth
VM attaches the volume through real Linux ublk. It writes and flushes 1,024
distinct 4 KiB blocks offset above 8 MiB, checks the bytes, and must exit with
a committed grant return before the runner kills the three voter VMs. The
first voter restarts alone: an enrolled holder exchanges packets with it but
must time out without creating a Linux device or a managed socket. After all
three voters reopen their original disks without `--create`, a fresh VM and
holder verify every block, an untouched final block, and bounds refusal.

The fixture builds only the common seed from the ordinary Pool library. It
does not simulate voters or the carrier. QEMU gets private raw images with
`cache=none`; the only network is a private socket switch with no host or
external interface. This is a whole-VM cut after acknowledged writes and
clean grant return. It is not a cut during a particular disk write, a
physical power cut, or a test of forced takeover after loss of the holder.
The timings are diagnostics, not the matched OpenZFS comparison.

From the repository on a Linux build and validation guest:

```sh
cargo test --locked -p tidefsctl --features full --test cluster_voter --no-run
python3 validation/clustered-ublk-cut/run.py \
    /path/to/installed/bin/tidefsctl /path/to/cluster_voter-test-elf \
    /path/to/vmlinuz /path/to/static/busybox /path/to/ublk.ko /path/to/new-output
```

Use the `cluster_voter` executable printed by Cargo. Supply an x86-64 kernel
with built-in virtio PCI, block and network and ext4 and a matching,
uncompressed ublk module. The runner needs Python 3.11+, QEMU with KVM
access, GNU cpio and gzip, OpenSSL, mkfs.ext4, and a C compiler with static
libc. Use `--accel tcg` only when hardware acceleration is unavailable.
The output directory must not exist; keep several GiB free on the test host.
The default 1,536 MiB member size is independent of the exported 64 MiB
volume. The append-only apply path currently stores a full 1 MiB chunk per
write. `--blocks 8 --member-mib 192` is a smoke test, not the gate.

Keep the CLI checksum, timings and console logs with the package provenance.
A passing console ends with `PASS: 1024 exact blocks after all three voter
machines restarted`. Do not count a Cargo-built CLI as installed-package
evidence; pass the actual package output without stripping or modifying it.

## Read the recovered volume through RXE

Add `--rxe-root /path/to/private-rxe-guest-tree` to use the read-only CLI
instead of a second writer grant for recovery readback. The guest tree must
contain `bin/rdma`, `bin/ibv_devinfo`, their runtime libraries and RXE provider
under `lib`, `lib64` or `usr`, `etc/libibverbs.d`, and the matching uncompressed
`ib_core.ko`, `udp_tunnel.ko`, `ip6_udp_tunnel.ko`, `ib_uverbs.ko` and
`rdma_rxe.ko` at its root. The build host also supplies iproute2 `ip`.
The fixture enables IPv6 link-local and installs the known neighbor entry at
both ends of its private link; the source and sink pin those trusted GIDs.

The fixture enrolls two separate read-only leaves on all three voters. Voter
2 starts `cluster voter --frame-source-config /source.json` when it reopens
its original disk. The source stages from that voter's applied Pool. The
reader VM starts `block attach-reader POOL_ID/DATASET_ID --quorum-config …`;
its managed socket owns the only consumer descriptor. The runner requires
exact data, bidirectional RoCEv2 traffic, device and socket retirement, and
separate committed sink and source returns. It sends `SIGTERM` to the source
voter only after the sink exits. This checks orderly shutdown; it is not a
writer-initiated recall or a competing takeover test.

On an operator network, use the actual pinned voter service addresses,
leaves, DNS names and incarnations in `quorum.peers`. Configure the source
with `quorum`, `source`, `sink`, `local_gid`, and `listen`; configure the
reader with `quorum`, `reader`, `source`, `source_address`, `source_name`,
`local_gid`, and `socket`. The fixture's `run.py` emits the schema and example
values. Each local `source`/`reader` credential specifies `id`, `incarnation`,
`certificate`, `key`, and `state_dir`; a remote endpoint specifies `id`,
`incarnation`, and `gid`. Keep local keys and state private and durable. Do
not delete activation markers to retry or infer a return from process exit.
Control uses mutually authenticated TLS. Cold payloads require a working
verbs route; there is no TCP payload fallback. RXE is not physical RNIC DMA
qualification. An eight-block run is a smoke test, not a package or performance
acceptance result.

With `--rxe-root`, add `--rxe-cut` to drop only peer RoCEv2 datagrams once
the sink is live, just before an uncached read. The fixture still allows
Raft and TLS control traffic. It requires a bounded refusal with no payload,
a committed sink return after the device and socket are gone, and an explicit
busy decision for a distinct enrolled writer while the source retains its
unsettled SEND. It does not interpret a provider error as completion or
qualify recovery from the retained grant.
