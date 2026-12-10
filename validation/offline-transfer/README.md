# Verify an offline TideFS package transfer

This gate transfers the default package, both native modules, and their
matching kernel to an empty Nix store. It checks every imported path against
its producer-side NAR hash and runs three recovery histories without access
to the producer store. It is not a signed distribution or a release pass.

Use a disposable x86-64 Linux host with local Nix, `zstd`, static BusyBox,
QEMU with KVM, a C compiler and the tools listed by the
[mounted recovery](../power-cut/README.md) and
[FUSE-to-native](../fuse-to-native/README.md) runners. Root is needed to
mount the empty receiver with the canonical `/nix/store` prefix. Do not
run this on a production host or pass the path of any existing store,
profile, or member as scratch.

From the exact candidate checkout, build with the locked inputs:

```sh
outputs=(default tidefsPosixVfsKmod tidefsBlockKmod linuxKernel_7_0)
nix build --offline --no-link --no-update-lock-file "${outputs[@]/#/.#}"
```

As root in that same checkout, use two new, absolute directories outside
the checkout, `$scratch` for temporary media and `$evidence` for logs:

```sh
mkdir "$scratch" "$evidence"
for output in "${outputs[@]}"; do
    printf '%s ' "$output"
    nix eval --offline --raw --no-update-lock-file ".#$output.outPath"
    printf '\n'
done > "$evidence/output-paths.txt"
unshare --mount --propagation private --net -- \
    bash validation/offline-transfer/check.sh "$PWD" "$scratch" "$evidence" /usr/bin/busybox
```

The receiver installs the transferred paths into one profile and checks
that both modules match the packaged kernel. Its tests cut the mounted
FUSE rename and ublk flush, then cut recovery again; verify a FUSE-written
member through native VFS; and replay a native block write that grows the
index and removes an old row through ublk. The gate records closure,
profile, binary, console and media hashes. It does not publish an artifact,
exercise guest or clustered carriers, or remove power from real hardware.
