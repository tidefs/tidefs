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
outputs=(default tidefsPosixVfsKmod tidefsBlockKmod linuxKernelStable)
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

## Installed receiver result

The gate passed on `tidefs/tidefs@d63a3f7a82367d688ddd1277df21d8889cfb91c3`
on December 11, 2026. A receiver with no network and an empty Nix store
rejected all six invalid inputs before import. It then verified 28 closure
paths, installed the four outputs in one fresh profile, and passed the
mounted FUSE and ublk recovery and corruption checks, the FUSE-to-native
readback, and the native block pending-intent recovery. This test used
one QA host with isolated namespaces and disposable signing keys; it was
not distribution of an official release or a physical power-loss check.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `430162c7eb01d802254bba7fc84ff504f01100eba8dd55e668181d953eeb0a1f` |
| Transferred archive (70,502,772 bytes) | `93e659d024229cfae1b8903da9c8fbabe001b29d2d33ca62ea036c522fa46b9d` |
| Identical producer and receiver closure manifests | `8383e4b1a53e6ca5afb0ef37c6a264bd39a123cc637a99700cf3018cdd8616cc` |
| Receiver runtime hash list | `d8a85252fcf527e297ac55c1c84125a70893f3123e856cba98fa1c84d538cd1c` |

The empty receiver repeated the gate on
`tidefs/tidefs@7254d2479204fe43524be61258365136d7fa2777` on December 12, 2026.
It rejected the six invalid inputs before import and verified all 28 store
paths. The installed package recovered the acknowledged FUSE rename and
ublk flush after two guest cuts, and refused corrupted payloads. The
FUSE-to-native fixture reopened the selected root read-only and handed back
exact file bytes and a hard link. The native block fixture recovered a
pending index-growth edit and verified all 2,048 blocks through ublk. These
checks used the test key and did not exercise ordinary native namespace
admission, clustered I/O, or physical power loss.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `34516a546904f0f5b67e07870456e8e3793b69c6a3927367131e0b60c4c3a958` |
| Transferred archive (70,863,060 bytes) | `c323199caf8db8ad209cf30a0175d937c59f976dee46bdf4c879aa322eeb6649` |
| Identical producer and receiver closure manifests | `35949fe78b63b443cb353d2780968af38e0510797068f31efe06c22848d3b733` |
| Receiver runtime hash list | `a10826e5a63621fb797dea3862b5de1ffe61ee95e38d7e24a49b4344a5d4a15b` |

### Linux 7.3.8 receiver

On December 12, 2026, the disconnected, empty receiver passed on exact
`tidefs/tidefs@d9d221b273b6ae5c18f71b58c96408af8ba32319`. All six invalid
inputs were refused before import. The receiver matched all 28 closure
entries to the signed metadata, checked the imported NAR bytes, and
installed all four outputs. The packaged boot image and both native
modules selected Linux `7.3.8`.

The installed package recovered the acknowledged FUSE rename and ublk
flush after two guest cuts and refused corrupted reads on both carriers.
Native VFS reopened the FUSE-selected root read-only and recovered the
file bytes and hard link. The native block test cut after the first flush,
replayed the pending index growth, and verified all 2,048 blocks through
ublk. The test used a disposable key and guest cuts, not an official
signature or a physical power cut. It covers neither clustered I/O nor
performance acceptance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `eab9961335806e9f5dc65c2bb17f54eaec387bb36774d9c928a3a9f22a4f3015` |
| Transferred archive (71,883,489 bytes) | `c7127df9f9b3580c622a5ba1ac2baa0e21f73d67a21c1e6bd4fe35f8575918ea` |
| Identical producer and receiver closure manifests | `f17c818c360549bdbf91a64c82e44a9a8ce01c928ab43e54f0373295fcdd783f` |
| Receiver runtime hash list | `30a64800867d973f23f65cd16eed3f2535af54558f940fb06571dd0489ca4e06` |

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
