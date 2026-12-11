# Verify an offline TideFS package transfer

This gate transfers the default package, both native modules, and their
matching kernel to an empty Nix store. The receiver verifies a detached
signature and the selected revision before import, checks every imported
path against its signed closure entry, then runs three recovery histories
without access to the producer store. The gate uses disposable keys. It
neither signs an official release nor grants release acceptance.

Use a disposable x86-64 Linux host with local Nix, `zstd`, static BusyBox,
QEMU with KVM, a C compiler, OpenSSH `ssh-keygen` with `-Y sign` and `-Y verify`, and the tools listed by the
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
    bash validation/offline-transfer/check.sh "$PWD" "$scratch" "$evidence" \
    /usr/bin/busybox "$(git rev-parse HEAD)"
```

The receiver installs the transferred paths into one profile and checks
that both modules match the packaged kernel. Its tests cut the mounted
FUSE rename and ublk flush, then cut recovery again; verify a FUSE-written
member through native VFS; and replay a native block write that grows the
index and removes an old row through ublk. The gate records closure,
profile, binary, console and media hashes. It does not publish an artifact,
exercise guest or clustered carriers, or remove power from real hardware.

## Verify a transferred bundle

Before receiving a bundle, obtain the full expected Git revision and the
publisher's public key through a trusted channel independent of the bundle.
Store the key in an OpenSSH allowed-signers file under your control, using
principal `tidefs-release` and namespace `tidefs-offline-v1`. Do not trust a
key, an expected revision, or the verifier itself from the bundle. You need
a trusted copy of the verifier and its sibling `manifest.sh`.

The publisher runs `manifest.sh` with the bundle directory and exact Git
revision, writes the result to `manifest`, then signs it with
`ssh-keygen -Y sign -n tidefs-offline-v1`. Transfer the resulting
`manifest.sig`, `manifest`, `output-paths.txt`, `closure.json`, and
`transfer.nix-export.zst` as regular files. Keep the signing key private.

Pass a new stage directory under a receiver-controlled parent with enough
free space to copy the bundle:

```sh
bash validation/offline-transfer/authenticate.sh \
    "$incoming" "$stage" "$trusted_signers" "$expected_revision"
```

If verification fails, do not import anything; discard the stage. If it
succeeds, use only the authenticated files in the stage. The gate exercises
that import, closure verification, and profile installation against an
empty store. Signature verification authenticates the publisher's choice
of bytes and revision; it does not prove that the publisher's build was
correct or that its tests passed.
