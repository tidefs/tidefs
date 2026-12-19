# Mixed ordinary `syncfs` comparison

Use a disposable x86-64 Linux QA guest with nested KVM. The runner needs
root, QEMU, Python 3.11 or later, static BusyBox, `cc` with static libc,
`readelf`, `cpio`, `gzip`, and `modinfo`. It also needs the decompressor for
any compressed modules (`gzip`, `xz`, or `zstd`). It does **not** load,
mount, or install anything on the outer guest. Each inner guest receives
one new image file, partitioned identically for both filesystems. It has
no network, no host device and no share of the host filesystem. Reserve
more than 2 GiB of scratch disk and 2 GiB of memory for the inner guest.

## Build the common kernel and reference

1. In a separate build directory, copy this fixture's `flake.nix`, the
   repository's `flake.lock` and `rust-toolchain.toml`, `nix/kernel-pin.json`,
   `nix/packages/linux-stable-kernel.nix`, its two local patches in
   `nix/packages/patches`, and `nix/vm/kernel-stable-config`. Preserve the
   relative paths. Append `CRYPTO y` and `CRYPTO_DEFLATE y` to the copied
   kernel fragment to supply the module's kernel zlib dependency.
2. Save the OpenZFS `zfs-2.4.5` tag archive as `zfs-2.4.5.tar.gz` in the
   build directory. Check SHA-256:
   `7faccc69904bff980ae9f33cef5ce5b84b1d5acba0b09b0961be8418c3969154`.
3. Run `nix build --no-write-lock-file --max-jobs 1 --cores 8
   --print-out-paths --no-link .#kernel .#modules .#userspace` there.
   Pass the resulting kernel's `bzImage` and the two OpenZFS outputs to
   the runner. The module derivation uses the same pinned LLVM as the
   kernel and adds the LLVM linker and binary tools to its own build
   inputs. The wrapped Clang needs one unused-argument diagnostic flag;
   otherwise the module build probe can incorrectly report that the
   built kernel does not support modules. The recipe keeps all feature
   probes enabled. Do not copy software into an installed kernel or toolkit.

## Run on isolated media

Copy `run.py`, `elf.py`, `init`, `stamp.c`, and `workload.c` into a private
run directory. Copy the parent fixture's `fault.c` there as `observer.c`.
Use the pinned Linux `tidefsctl` containing the experimental selector
switch. Pick a fresh output directory under that private run directory:

```sh
sudo python3 -Bu run.py "$cli" "$kernel/bzImage" /usr/bin/busybox \
  "$userspace" "$modules" "$output" --mode smoke
```

Run `--mode matrix` into a new output directory only after smoke passes
and while no builds or other benchmarks are running. It reports three
rotated runs each of OpenZFS and both TideFS cache modes, with reuse on
and off. Each run begins from a reseeded image. The primary metrics are
settled useful throughput and p95 from the start of the directory
operation to `syncfs` return. Keep both `.run` and `.cold` consoles.
`--mode trace` produces separate opcode-correlated member call counts for
TideFS. Do not use the trace for latency. The two `tidefs-*` modes omit
OpenZFS; they are not a reference comparison.

The epoch includes all file writes, namespace changes, barriers, close
and Pool drain/export. It excludes boot, seed, import, cold verification
and scrub. `syncfs` behavior and later home writes need not be implemented
identically by the two filesystems. No clean export here substitutes for
an unclean recovery cut or proves physical power-loss behavior.
