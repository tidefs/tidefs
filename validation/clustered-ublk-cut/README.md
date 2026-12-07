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
