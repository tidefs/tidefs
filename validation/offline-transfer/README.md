# Install and test an offline TideFS pilot package

## Install a transferred pilot bundle

Use a disconnected x86-64 Linux test host with local Nix, Bash, Python 3,
`zstd`, `modinfo`, and OpenSSH `ssh-keygen` with `-Y verify`. The installer
uses the local Nix store and needs permission to import to it. It does not
need QEMU, access to the build host, or a signing key.

1. Obtain the expected full Git revision and the publisher's public key
   through a trusted channel independent of the bundle. Enroll the key in
   an OpenSSH allowed-signers file under your control, using principal
   `tidefs-release` and namespace `tidefs-offline-v1`. Use a trusted checkout
   of the expected revision for this installer. Do not take the installer,
   key, or expected revision from the bundle.
2. Receive the publisher's five files in one directory: `manifest`,
   `manifest.sig`, `output-paths.txt`, `closure.json`, and
   `transfer.nix-export.zst`.
3. Set `install_dir` to a new absolute path under a receiver-controlled
   directory with enough space to stage the archive. The local Nix store
   also needs space for the uncompressed closure. Run:

   ```sh
   bash validation/offline-transfer/install.sh \
       "$incoming" "$install_dir" "$trusted_signers" "$expected_revision"
   ```

4. Use `"$install_dir/profile/bin/tidefsctl"` for the pilot operations in
   the [project README](../../README.md#install-the-pilot-package). For the
   native modules, use the packaged `profile/bzImage` kernel. Keep the
   install directory in place and use a separate directory for each revision.
   The `revision` file records the exact installed Git revision. The
   profile also includes `bin/tidefs-sume-launch`, `bin/tidefs-card-owner`,
   and `bin/tidefs-sume-pci-preflight`.
   Use the [SUME deployment procedure](../../gateware/frame/README.md#provision-sume-from-named-storage-owners)
   to run the installed launcher with the trusted supervisor. It starts
   the card owner with inherited Ethernet and control descriptors. The
   installation does not qualify a physical card.

   In the card-model test, the imported profile booted Linux 7.3.8.
   After syncing writes through virtio-fs and virtio-blk, Linux cold-booted
   and checked the exact contents of both datasets on the same Pool.

The installer rejects an unauthenticated bundle before import. If a later
check fails, the requested `profile` is not published; already imported
paths can remain in the local Nix store. An existing installation is not
updated. The signature authenticates the publisher's choice of bytes and
revision, not build correctness or release acceptance.

## Prepare a pilot bundle on the connected host

Use an x86-64 Linux host with local Nix, Bash, Python 3, `zstd`, and OpenSSH
`ssh-keygen` with `-Y sign`. The publisher needs permission to build in the
local Nix store. This produces the installer's five input files without running
the empty-store or recovery tests. Use only a signing key authorized for this
pilot. Keep the key outside the checkout and bundle.

From a clean checkout of the intended revision, set `bundle_dir` to a new
absolute path outside the checkout with an existing parent directory. Take
`expected_revision` from the revision you intend to sign, not from an
untrusted bundle. Set `signing_key` to the authorized key outside the checkout.

```bash
bash validation/offline-transfer/prepare.sh "$bundle_dir" "$expected_revision"
ssh-keygen -Y sign -f "$signing_key" -n tidefs-offline-v1 "$bundle_dir/manifest"
```

The manual Release Candidate workflow runs the same producer and uploads its
four files as `release-candidate-offline-unsigned-<attempt>`. It does not have a signing
key. If reviewing an artifact instead of building locally, independently
identify the repository and full revision, check the selected run and its Nix
job outcome, and check the candidate output bytes before signing. Compare the
manifest regenerated with the independently selected revision and compare the
package to an independently reproduced build; a matching manifest alone does
not establish that the package was built from that revision. Sign only files
under the signer's exclusive control after verifying them. The installer will
reject the unsigned artifact as delivered by CI.

Transfer the bundle directory only after signing succeeds. Give the receiver
the full revision and the signer's public key through a trusted channel
independent of the bundle. This is pilot preparation, not official release
signing or acceptance.

## Compare an independent rebuild with the installed closure

The detached signature authenticates the transferred bundle. An independent
rebuild tests a different claim: that the selected source and locked inputs
produce the same package and dependencies. For the rebuild, use a separate
operator-controlled builder with a clean checkout of the independently
selected full revision. Stage the locked dependencies and toolchain, but do
not import the candidate transfer or any of its four product outputs. Check
that those outputs are absent before compilation. Build them locally from
source with substitutes and remote builders disabled, and keep the build log
and exact inputs. A cache hit for a product output does not count.

On the disconnected builder, set `rebuilt` to a new absolute directory
outside that checkout and `expected_revision` to the independently selected
revision. Use a private local store, not a shared daemon or a remote store.
Evaluate all four paths only to check their absence before any build. Record
output paths from the links created by the succeeding local builds, not from
that evaluation or from the publisher's bundle.

```bash
(
    set -euo pipefail
    export LC_ALL=C NIX_REMOTE=local
    test "$(git rev-parse HEAD)" = "$expected_revision"
    test -z "$(git status --porcelain --untracked-files=all)"
    checkout=$(pwd -P)
    [[ "$checkout" = "$(git rev-parse --show-toplevel)" && "$rebuilt" = /* ]]
    rebuilt=$(realpath -m -- "$rebuilt")
    case "$rebuilt" in "$checkout"|"$checkout"/*) exit 2;; esac
    mkdir -- "$rebuilt" "$rebuilt/roots"
    nix --version > "$rebuilt/nix-version.txt"
    targets=(default tidefsPosixVfsKmod tidefsBlockKmod linuxKernelStable)
    nx() { nix --extra-experimental-features 'nix-command flakes' \
        --option substituters '' --option builders '' "$@"; }
    for output in "${targets[@]}"; do
        path=$(nx eval --offline --no-update-lock-file --raw \
            ".#packages.x86_64-linux.$output.outPath")
        [[ "$path" =~ ^/nix/store/[a-z0-9]{32}-[^/[:space:]]+$ ]]
        invalid=$(nix-store --check-validity --print-invalid "$path")
        if [[ -e "$path" || -L "$path" || "$invalid" != "$path" ]]; then
            printf 'Product output is not absent: %s (%s)\n' "$output" "$path" >&2
            exit 1
        fi
        printf '%s %s\n' "$output" "$path"
    done > "$rebuilt/pre-build-absent.txt"
    for output in "${targets[@]}"; do
        nx build --offline --no-update-lock-file -L \
            --out-link "$rebuilt/roots/$output" \
            ".#packages.x86_64-linux.$output" >> "$rebuilt/build.log" 2>&1
        path=$(readlink -e -- "$rebuilt/roots/$output")
        printf '%s %s\n' "$output" "$path"
    done > "$rebuilt/output-paths.txt"
    cmp -- "$rebuilt/pre-build-absent.txt" "$rebuilt/output-paths.txt"
    mapfile -t roots < <(cut -d ' ' -f 2 "$rebuilt/output-paths.txt")
    nx store verify --offline --recursive --no-trust "${roots[@]}" \
        > "$rebuilt/verify.log" 2>&1
    bash validation/offline-transfer/closure.sh "${roots[@]}" > "$rebuilt/closure.json"
    printf '%s\n' "$expected_revision" > "$rebuilt/revision"
)
```

Keep the verification log with the rebuild record. On the other side,
use the records written by the disconnected installer in its successful
`install_dir`, not copies taken from the incoming bundle. Compare the
canonical metadata, not the compressed transfer bytes:

```bash
(
    set -euo pipefail
    printf '%s\n' "$expected_revision" | cmp - "$rebuilt/revision"
    printf '%s\n' "$expected_revision" | cmp - "$install_dir/revision"
    cmp -- "$rebuilt/output-paths.txt" "$install_dir/output-paths.txt"
    cmp -- "$rebuilt/closure.json" "$install_dir/closure.json"
)
```

A mismatch stops the review. The closure comparison includes each path's
NAR hash, size, and exact references. Matching receipts do not prove that
the rebuild was independent: the operator must also retain the build
record. Nor do receipts replace release signing, carrier tests, or any
physical gate.

In the `67ddb6080` QA rehearsal, a separate local store verified the
same archive that the disconnected receiver installed. The four roots and
all 42 closure entries agreed. Changing only the revision, a root path, a
NAR hash, a NAR size, or a reference each failed the comparison. No new
compilation or independent operator took part in this rehearsal.
Check list SHA-256: `884027688a81d84c00c6dad8832f3b0a2b8aac383df8903f0057dfeb058dddf1`.
QA-disk copy manifest SHA-256: `f99b10a79f494da642c8578d95da5dbcc0c4042e357530692c30480fb0a9b231`.

## Run the empty-store recovery gate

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

The operator installer repeated this transfer and all three recovery
histories with the same package and runtime hashes. It also rejected two
correctly signed bundles after import: one with mismatched closure metadata
and one with swapped module roots. Neither rejection exposed a profile. The
operator gate log SHA-256 is
`5d085abf4702b42f1b055800e67fd6e695fb4607f028ed57c251637b4eb660c6`.

The clean published revision
`tidefs/tidefs@6af5a2d983f469cf221576d8e28c934e4dd9c346` repeated the
operator install on December 12, 2026. A disconnected, empty receiver
rejected all six invalid inputs before import and both signed inconsistent
bundles before profile publication. A second empty store accepted that
revision, verified the 28-path closure and matching Linux `7.3.8` modules,
and passed all three mounted recovery histories. Signing used a disposable
key. This does not qualify official distribution, clustered I/O, physical
power loss, or sustained performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `5f870bc60a2379ff5fc083c07436fb18a6da0df3614dd79c88806b2e6454b5c6` |
| Transferred archive (71,590,798 bytes) | `92faf36eac2f7f45b387773090ec6fd9c3d31d747e58d80e63536512b6c5f2fc` |
| Identical producer and receiver closure manifests | `993d2f9e8ee1720243d77743b99d24ef95d646b0a84043da80290291f5c6c35f` |
| Receiver runtime hash list | `197fac91d3663febd61fa71c768b1bac6bb6be14e8f817ccf152168b09859046` |

The disconnected receiver also passed all eight refusal controls and all
three local mounted recovery tests on the published revision
`tidefs/tidefs@5432ceb514a8921deb1b9426ba5e9362bda10a02` with the same
Linux `7.3.8` image. Archive SHA-256 (71,612,202 bytes):
`071163920d7a97c82ade8b7cb456e99d1d646d8f5f217f26712e8558927f4173`.
Gate log SHA-256:
`80d819f97631ab08f27297ec1dc1c0bd50f96934ec1e24d5f7a714fcf65a7f06`.

The disconnected install repeated on December 12, 2026 on
`tidefs/tidefs@39d5cac6db7c0ef6c3041ece6755fde346646ba3`, which includes the
serial FLUSH packing changes. All eight refusal cases and three local
recovery tests passed. The receiver verified the same Linux `7.3.8` image
and all 28 closure paths. This qualifies the installer and those recovery
cases, not sustained write performance or official signing.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `287d0a03cc639e042c0cf3398440ecaca394cbfed42ff753784adb75005a865b` |
| Transferred archive (71,646,295 bytes) | `bcdf9675189fa7fc9559691272ec0e15a866226ffc27329c72fb2067d0f9cbde` |
| Identical producer and receiver closure manifests | `356987454e02b874009194bf33fee363f0aef39fb4dcc250931f9cf7cb5cda10` |
| Receiver runtime hash list | `6d093631fb9def90fe1722581ce0420bb3e4ac552273480e4208958d57ee3a9c` |

On December 12, 2026, the disconnected receiver repeated the installation
on `tidefs/tidefs@cffc044a1c81e21c5971b67d121ff2b093fe1c3a`. It again refused all eight invalid bundles
and verified 28 closure paths on packaged Linux `7.3.8`. The local FUSE
and ublk cut recovered the acknowledged rename and volume flush and
refused damaged data. The two native cases recovered the selected raw
bytes and hard link, and the 2,048-block volume with a pending intent.
This run used a disposable signer. It does not qualify clustered I/O,
the separate mirror replacement test, or sustained performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `2a1991e1e589ce87e808c221f8988c745c0dd4addefaec3bc4e16abf23f2dd85` |
| Transferred archive (71,898,361 bytes) | `064df67688ca46cf56462019354edfc9aa46c4d5667d966158b357034ea7a154` |
| Identical producer and receiver closure manifests | `bf5ff65b6c1e90e7e7d12b44cd7acbb7de9d40aae7f905ad0f7d319b6268fb2b` |
| Receiver runtime hash list | `7f2d928b93b884b15daaf21184a2d15f543ba32393a00a52e6bf52488da19aae` |

<a id="offline-verified-5a17a5eb"></a>

The disconnected install of `tidefs/tidefs@5a17a5eb1768aa2c5da21f61e4f5142ebce3fa39`
passed on December 13, 2026. The receiver refused all eight invalid
bundles, verified all 28 closure paths on packaged Linux `7.3.8`, and
passed the local FUSE and ublk crash and corruption checks and both
native recovery checks. This package includes the native same-directory
replacement change and the append-only clustered voter offer change;
these installer checks do not exercise either change directly. QA used a
disposable signer, not the distribution signing key.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `1e0d719a4f83105b2e0642f0b8801f2351b86627d71a6d3fb050b71beab2d892` |
| Transferred archive (71,580,664 bytes) | `d476986060ce710e428b4988262b4aeefb8b1e23d0a4a3df891c046ac4a4dd3d` |
| Identical producer and receiver closure manifests | `fa14ae9452f671f61955a4ef4bd14c23fe2ca56a247152bf1755f4cf748782da` |
| Receiver runtime hash list | `a8c88ca7a9dad05ae688a902cbb41898607e1bfeb613a688c1c0f7d8d7cf112f` |

<a id="offline-verified-a2b1f21e"></a>

The disconnected install of `tidefs/tidefs@a2b1f21e8d9a9a1e25eef924e63315f7a2f4690b`
passed on December 13, 2026. The receiver refused eight invalid bundles
and verified all 28 closure paths on packaged Linux `7.3.8`. The
local FUSE/ublk crash and corruption checks and both native recovery
checks passed. This used a disposable signer and does not qualify
clustered recovery or performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `ff87fd73d8556c6a1eb022f64b04c36cc7ca8aa2c0f9d0238e2d0a7c85db1444` |
| Transferred archive (71,945,332 bytes) | `ff3929a63e69223da5a8793c786e6668e4a9997dd78aa9a93d1bd8b90d2b0a8a` |
| Identical producer and receiver closure manifests | `b350d2c10c3d33c1be3ab05f02bd3f30a237c8f4afef4d00bf56ab76605e7190` |
| Receiver runtime hash list | `67f57856483a25233f91bf7d8e2f3ae840c9d53eae9724a68e691b0b5ef835a1` |

<a id="offline-verified-9aee41c3"></a>

The disconnected install of `tidefs/tidefs@9aee41c369ff826ba894667fbdfda57aa0c8375d`
verified all 28 closure paths on packaged Linux `7.3.8` on December 13,
2026. All eight invalid bundles were refused. The local FUSE/ublk crash
and corruption tests and both native handoff recovery tests passed.
This run used a disposable signer. It does not qualify native `rmdir`
recovery, clustered recovery, or performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `188a6d284ba2234cfb93e9990cb0410de7ec5b19338166c8d0da7c1e22dc5080` |
| Transferred archive (71,488,291 bytes) | `daa1a74a84cd22303b4c8b236587c68171f29eca008178bed93fe19b4480bd5f` |
| Identical producer and receiver closure manifests | `3282ec4fe9441a962c9b363ccd48dce991a60543ec8506a9c28e88fb4be3a9b6` |
| Receiver runtime hash list | `762c23b4d8f5dcedf5f53b0d293807b5ef1e45b7a2abf2af0cb16750226ff88b` |

<a id="offline-verified-04260319"></a>

The disconnected install of `tidefs/tidefs@0426031904c80fb45dc4734343e81d9734a21424`
verified all 28 closure paths on packaged Linux `7.3.8` on December 13,
2026. All eight invalid bundles were refused. The local FUSE/ublk crash
and corruption tests and both native handoff recovery tests passed.
The [rename acceptance run](../local-volume-snapshot-identity/README.md#a-fixed-package-refused-the-invalid-rename)
used this receiver's CLI and kernel. This used a disposable signer and
does not qualify clustered recovery or performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `12dc9b97062ee8d11694774512567216f6efec18af80bca6906f71b2d364af4e` |
| Transferred archive (71,880,183 bytes) | `abab6ab1d0033479418dbe936ec182bd6337078b2fd671bb53083745c48eb597` |
| Identical producer and receiver closure manifests | `a00601081e4524c0b8befdd134ca9704eeac84124d6f7ed063668ca31e38176a` |
| Receiver runtime hash list | `afb98d2c23e83ada433cbe5927903a705c0d8a9b9a9f9b9e3e8d472960893299` |

<a id="offline-verified-fea336e2"></a>

The disconnected install of `tidefs/tidefs@fea336e20cbc01b077d7ecc1dbedad2c51c05bbe`
verified all 28 closure paths on packaged Linux `7.3.8` on December 13,
2026. All eight invalid bundles were refused. The local FUSE/ublk crash
and corruption tests and both native handoff recovery tests passed.
This used a disposable signer and does not qualify clustered recovery
or performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `ac7de5b1501d81166f1fc49635baa086c726e05f33fdc8a354b2cc2fb5dc62a3` |
| Transferred archive (71,644,734 bytes) | `095e335caa68ee54fe9d17638764e586c38d39f92e49a7d69785a9f53b6cb754` |
| Identical producer and receiver closure manifests | `29a8c4c2995da2e239791c4ebbbe54c33df5c5d00000c9a10756a9894d153258` |
| Receiver runtime hash list | `148137f6b948a75ad3685c4b16f62cd9483a374468b7fd4ff770834036235003` |

<a id="offline-verified-5a234a43"></a>

The disconnected install of `tidefs/tidefs@5a234a431cf892f1cc044e6e95cd7200bd36a462`
verified all 28 closure paths on packaged Linux `7.3.8` on December 13,
2026. All eight invalid bundles were refused. The local FUSE/ublk crash
and corruption tests and both native handoff recovery tests passed.
This run used a disposable signer. It does not qualify clustered recovery
or performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `b0c26e37498bfa39c31fab46334715fbaed00fa7dd1e8cc8d26cc2b0ebb86719` |
| Transferred archive (71,683,553 bytes) | `d8b724fc3448cdcab5c61c2cc8dc22dfa5be050026ca60f4f8ca40d743193fd9` |
| Identical producer and receiver closure manifests | `b1a46686d454ae8d3241b6c2075d796ee08af5158dcd71e7d3e072b0f943010a` |
| Receiver runtime hash list | `d73de5d61ac4fc0bdab333b51d0fb39ff27fd08d4b4d8580d699b7d9fc09aac3` |

<a id="offline-verified-dc725333"></a>

The disconnected install of `tidefs/tidefs@dc7253331c2c0a80b543d4fe0b6eda0d14610963`
verified all 28 closure paths on packaged Linux `7.3.8` on December 13,
2026. All eight invalid bundles were refused. The local FUSE/ublk crash
and corruption tests and both native handoff recovery tests passed.
The [clustered FUSE election repeat](../clustered-filesystem/README.md#election-sync-on-offline-verified-dc725333)
used this receiver's CLI. The bundle used a disposable signer. These
results do not qualify clustered block recovery or performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `9a1c3d0e0ef8dae93f8a6d9239adb02f7ba165eaf54a56dfd4fa23190321fc51` |
| Transferred archive (71,719,323 bytes) | `c236b7c0c25cb5e123ba3aea43557ffd9274dd9c7628f894076f7f5899b851d4` |
| Identical producer and receiver closure manifests | `eeb3ce46114d2c5378e2514ca8ad899ae4a7bec9373a2ff438801c834945467d` |
| Receiver runtime hash list | `413d8b2cadecbcd2a4ec401d70e243ea1a37cff93bbc56c40fde7f312bf14b03` |

<a id="offline-verified-50bbd0af"></a>

The disconnected install of `tidefs/tidefs@50bbd0af88c43e1255e193369c239cc8e06638b0`
verified all 28 closure paths on packaged Linux `7.3.8` on December 13,
2026. All eight invalid bundles were refused. The local FUSE/ublk crash
and corruption tests and both native handoff recovery tests passed.
This run used a disposable signer. It does not qualify near-full refill,
clustered recovery, or performance.

| Artifact | SHA-256 |
| --- | --- |
| Gate log | `fb07cc375d52d5a854e8b63f8a46e33d2e378e37e09863ad04e670b53b66dead` |
| Transferred archive (72,050,283 bytes) | `11624e8d3c0db886b135cd0fe6503a106e72653b7e4d9988287f1c2e8eb9226d` |
| Identical producer and receiver closure manifests | `32cea7ae86a36584766694590c4c01db51424d5175e77a55160aa280c77cd154` |
| Receiver runtime hash list | `4a628608737e887f4003383f6331ee747b48ec82a58eddea0eefd552ac73c882` |

<a id="offline-verified-dad3def9"></a>

The disconnected install of `tidefs/tidefs@dad3def963bb7b32ae1cab51b9e76bdfdeef61a1` verified all 28
closure paths and rejected all eight invalid bundles on December 13,
2026. A second run with identical receiver runtime hashes passed the
three local crash, corruption, and native handoff gates. The first run
returned the expected `EIO` on a corrupted volume. The guest printed the
read-only process log after its shell's `wait` returned, but printed
neither a marker for refusal of a fresh writable attachment nor a guest
exit marker. The console does not show whether the read-only process
exited successfully, whether the device had disappeared, or whether the
next attach started. The second run completed both checks. One pass does
not explain the first timeout or qualify shutdown reliability.

| Artifact | SHA-256 |
| --- | --- |
| First corruption console | `711c0af3b0d9f9e0864eb78308b3a9f356f6d71c9f0171f659183e1e4b11d3c0` |
| Second gate log | `7c6d70ee187fbadd13b1a7a9a539bd9ba4bb92327642488cceab6f52d68003be` |
| Transferred archive (71,712,612 bytes) | `82ed839335dbf5ffe840fd7f3d5be7e569d4e017268bfa8466b7a149358b520c` |
| Identical producer and receiver closure manifests | `8affca60264d419605e690fc9d9073d8264997b19420486519533a62a8179a62` |
| Receiver runtime hash list, both runs | `577d31fae10ff43b1fb3c9fcaf14390090160ca4ec50657df1b53d773442112c` |

On December 13, 2026, the gate passed on
`tidefs/tidefs@4d558cf2ec17d5a6d01bd02715f7ef563d98504a` with Linux 7.3.8.
The offline build used the locked inputs for all four outputs. The isolated
receiver authenticated the bundle, checked 28 closure paths and installed
one profile into an empty store. It rejected six invalid inputs before
import, and two signed but invalid inputs before publishing a profile.
The installed outputs passed mounted FUSE and ublk recovery and corruption
checks, the FUSE-to-native readback, and native block replay through ublk
with all 2,048 blocks checked.

A second empty receiver repeated these checks and booted the 22 focused
ordinary native cross-directory rename cases from the installed profile.
Both inline and indexed parents passed. The cases checked native and FUSE
readback after an acknowledged move and after recovery of a prepared move.
They also verified that a damaged prepared destination was refused without
writing the member. This run used disposable test signing keys and virtual
machine and I/O cuts; it does not qualify distribution under a release
key, the guest or clustered carriers, FPGA, physical power loss or
performance.

| Artifact | SHA-256 |
| --- | --- |
| Transferred archive (71,716,565 bytes) | `ee0f7abfb2fdae05d2c93969ee40c44a732f0480b21e5b2001e1b845fcac53fe` |
| Identical producer and receiver closure manifests | `3f4be790207fcaf49f77cb3fc48a468038a5881f27e5766a68b01ee189419ea4` |
| Receiver runtime hash list | `5a9de86f6fb72569ec4725f4879c37b39b3725599ba7ac1c79d0c4366039047b` |
| Receiver evidence manifest with focused rename cases | `6ac24fc055295fc7708d8a7d156a93a719b45849af8f6490da4f4a37045747f7` |


<a id="corruption-shutdown-repeat"></a>

Replaying only the corruption boot from cloned post-cut images did not
reproduce the timeout. All six alternating software-emulated boots
(three each for `50bbd0af` and `dad3def9`) finished within the original
55-second limit. Powerdown took 15.235–18.175 seconds on `50bbd0af` and
14.770–20.027 seconds on `dad3def9`. The two diagnostic KVM boots shut down
but did not satisfy the exact console check: the kernel's block I/O log
interleaved with the user-space `EIO` marker on both revisions. Those
boots do not count as passes. The first end-to-end timeout remains unexplained.
Timing summary SHA-256: `f0fffaa03c6989369d8b10039277a201b5730a26c72bd7d6a1d655d8098f3359`.

The original failing initramfs redirected the read-only CLI output to a
file and copied it to the console only after `wait` returned. This rules
out a read-only process still stuck in drain or device deletion at the
last observed line. It does not show the result of the following device
check. The repeats above omitted the intervening verification boot that
preceded corruption in the original run; they are not full replays.
Original failing console SHA-256:
`711c0af3b0d9f9e0864eb78308b3a9f356f6d71c9f0171f659183e1e4b11d3c0`.

**Verify-to-corrupt replay.** On December 13, 2026, four alternating
pairs replayed both original guest boots on separate copies of each
signed build's post-cut image (`dad3def9` and `6c4eb1c3`). Each pair used
the original software-emulated runner, the same packaged Linux `7.3.8`
image, and each build's own initramfs. All eight arms verified the file
and volume before corruption, returned `EIO` on both damaged reads,
refused writable attach, and exited within the original time limit.
The original timeout did not recur. These replays do not establish its
cause or qualify shutdown reliability.

| Paired replay evidence | SHA-256 |
| --- | --- |
| Fixture manifest | `3dd72b3c628bb251764b842c41a316b324ae64bd0bd1a2e1f125c5bce12838b5` |
| Run log | `3bc41da379253166dc298cbc1fc7c512cf876c6661417ce9228bad35dc1c5cb5` |
| Outcomes | `17c62c75fa81e37d6842da8ef08043e1f2b780cfd7495b68c5ae7101c162c196` |
| Verify and corruption console manifest | `ee39d66b7a622d239841ec250a9452267a1aa07357da4eb97b4621d577b7d0f2` |


**Observe the teardown boundary.** The corruption fixture now reports
when the read-only process returns, whether the block device is still
present in sysfs, and when the next writable attach starts and returns.
It does not retry or extend the deadline. One verify-to-corrupt replay
on each of `dad3def9` and `6c4eb1c3` changed only the corruption guest's
initializer. Both read-only processes exited with status 0 and no
block device in sysfs. Both writable attaches exited with status 1 and
`DigestMismatch`, leaving the damaged image unchanged. The timeout did
not recur. Console manifest SHA-256:
`91545e2170f8eb75940c7db760e354c1e417348ad6fe28d2590eb86bf34abf40`.

<a id="offline-verified-5466ee2c"></a>

The disconnected install of `tidefs/tidefs@5466ee2cb64c68a8c7df6599e58dcb0e0061ad57` on December 13, 2026
verified 28 closure paths and rejected all eight invalid bundles. With the
packaged Linux `7.3.8` kernel, all three local recovery gates passed on the
first run: crash and corruption, FUSE-to-native, and ublk-to-native. The
corruption gate completed read-only shutdown and refused the subsequent
writable attachment. This pass does not resolve the earlier intermittent
shutdown timeout or qualify all Product Contract rows.

| Artifact | SHA-256 |
| --- | --- |
| Transferred archive (71,719,038 bytes) | `ebbded9d32eadd850fca9b3f66592d472680dc9b0ee3cf9e49970d1726cf40e0` |
| Identical producer and receiver closure manifests | `e01e994fea73b206d47f1f1387aa4b2b7168923a0a195caa51f2ed44ec3abf3a` |
| Receiver runtime hash list | `d7567aada6e730627c0d55fc0a2782420d2e299ba1b307b3cc1b2851d876fdc5` |
| Gate log | `4df66e495e2da5be020b6695d1b8f1097d8eb3e15cee40a39f4afcd2e7a96595` |

<a id="offline-verified-c70a3f29"></a>

### Disconnected install of `c70a3f29f`

On December 13, 2026, the disconnected receiver installed
`tidefs/tidefs@c70a3f29fcf6333c148ff29da2f0004744eccecd` with Linux 7.3.8.
It verified the signature, matched all 28 closure paths and installed the
four outputs in one profile. It refused six invalid archives before
import and two signed invalid inputs before publishing a profile.

All three recovery gates passed on the first run. The mounted FUSE and
ublk fixtures recovered exact acknowledged bytes after separate guest
cuts and refused reads and writable import after corruption. The native
filesystem reopened the selected file and hard link. The mixed native
block fixture replayed the pending height change through ublk and checked
all 2,048 blocks. These gates do not cover the shared checkpoint cut,
clustered carriers, physical power loss or sustained throughput.

| Artifact | SHA-256 |
| --- | --- |
| Archive (71,722,687 bytes) | `490bde6543e184172db322a43753e8f9ed4beb5c1562754f467fca5a661894ca` |
| Identical producer and receiver closure manifests | `289e248abdbd4285687886c6de6853aa153638abd82a65ab99e133a8e2f2f965` |
| Receiver runtime hash list | `5b76b3570630395b8a31987fdb1008a1f8c061d4e96a5da6ca3f6d4d1d730920` |
| Mounted FUSE/ublk recovery log | `12a3beb578b97caa1c881d2bb76b6e1802ca779da985b0f93aa9322fe44824e7` |
| Native filesystem recovery log | `af64a619abdca8261d7a7d0e4517a52a498d59552512ad5506012d78fbcb1707` |
| Native block recovery log | `a4def225049385fe6d3f19e0c64d77623bf7984d3c687685ca15d65d9083504f` |

<a id="shared-guest-cut-c70a3f29"></a>

### Shared FUSE and ublk recovery on `c70a3f29f`

The disconnected install at `tidefs/tidefs@c70a3f29fcf6333c148ff29da2f0004744eccecd`
passed `validation/power-cut/run.py --mixed-sustained short` with the
installed CLI and packaged Linux 7.3.8 on KVM. On one 16 MiB raw member,
the original ublk and FUSE descriptors acknowledged 12,288 block and
1,536 file overwrites. QEMU received `SIGKILL` at the final acknowledgement,
with the descriptors still open. The raw inventory selectors agreed at
epoch 58. A fresh guest checked the exact volume, file, clone, saved file,
and rolled-back snapshot contents, including the reserved hole.

The stock `--ordinary-ublk-prefix` fixture did not reach its intended
pre-selection stop on this build. The warm guard sync passed, then the
guest acknowledged the armed sync instead of stopping at the required
prepare marker. The runner rejected the trial. It did not reach the
second cut or either recovery arm. This is not a data-loss observation.
The [repaired selector fixture](../power-cut/README.md#named-singleton-ublk-cut-during-shared-checkpoint-preparation)
then passed two complete trials on the same installed runtime. Each cut
before either normal selector recovered the predecessor. Each cut before
the second normal write also recovered the predecessor: the first write
was visible in the guest but did not survive the cut without the joint
barrier. Both post-barrier cuts retained both new copies and the witness;
after erasing both normal copies offline, both fresh guests recovered the
exact successor from the witness. The interrupted sync never replied.
All fresh owners verified the full mounted file and volume, then advanced
both and exported cleanly.

The fixed-working-set cut also does not qualify near-full refill,
OpenZFS throughput or physical power loss.

Rocq 9.0.1 checked the exact `PreparedReceiptWitness.v` and
`SharedSelectorCompletion.v` modules. All 22 printed assumption checks
were closed. The models describe selection and acknowledgement rules;
they do not prove that the installed I/O followed those rules.

| Artifact | SHA-256 |
| --- | --- |
| Fixed-working-set cut and recovery log | `8ed8b10ac53872e1e987f66f6dec6e562203af865bba99ac604c815384696ea6` |
| Repaired selector cut and recovery log (both trials) | `2e89fbb8f600c0d57c46dc79ff1f9067684a960b4c5cb868c3bc86f30b51a6ed` |
| Raw console where the prepare stop was missed | `1a54cdc22878fe17970a80118e51a8c705d4605422aa8160873a20fd0cd004bb` |
| Selector witness model assumptions | `9142003af0ddfc667b3be918398301beda2b58ef86b659f73c468d6f1ff51d73` |
| Shared completion model assumptions | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

<a id="offline-verified-985546fd"></a>

### Disconnected install and clustered FUSE elections on `985546fd`

On December 13, 2026, the disconnected receiver installed
`tidefs/tidefs@985546fdf31bbd758a1e85c1e4867fbd508af4e0`. It checked the signature and 28 closure
paths, refused eight bad inputs, and passed all three local recovery gates
with the packaged Linux 7.3.8 kernel on the first run.

The same installed CLI ran the [mounted election fixture](../clustered-filesystem/README.md#repeat-elections-after-a-split)
on Linux 6.8.0-147-generic in private network and mount namespaces. The
first overwrite or `fsync` after stopping the leader succeeded in all 12
trials without a retry. Each trial also checked exact journal edits,
retained descriptor data, minority sync refusal in 3–4 ms, cold readback,
and grant handback.

| Stopped voter | First overwrite | First `fsync` |
| --- | --- | --- |
| 1 | 2 passed, 1.774–1.776 s | 2 passed, 1.756–1.757 s |
| 2 | 2 passed, 2.523–2.525 s | 1 passed, 1.756 s |
| 3 | 2 passed, 1.771–1.775 s | 3 passed, 1.753–1.765 s |

Rocq 9.0.1 checked the exact `QuorumCut.v` and `FilesystemMount.v`
modules. `filesystem_repeat_gap`, `isolated_cannot_form_quorum`, and
`sync_recheck_needs_pair` had no global assumptions. The timing theorem
assumes regular ticks and no delay for a shorter log; the trials do not
establish a failover deadline or rate, qualify clustered block, or test
sustained performance.

| Artifact | SHA-256 |
| --- | --- |
| Archive (71,700,326 bytes) | `4365c6b78a526ea879791bceb43f4ede1262798814bc8d936c2b232c4df88d7b` |
| Identical producer and receiver closure manifests | `edc122bf21014ec053aa1856056f95b52044c6034b1e4d40d4f890564f8dc17a` |
| Receiver runtime hash list | `23b16e571c70e003a0f566102cc7f81f88df39e99d9003189699301939f60b43` |
| Mounted election log | `36d8423c02694294f32085f5ff493cd874d7d64924ca633fcc0d05d2de118d04` |
| Election trial outcomes | `83dee8ff7a3f442ae386f9b4bf1979a38893a5bd946d9c6f31d02ce436bea8d9` |
| Model assumptions | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

<a id="offline-verified-ce796359"></a>

### Disconnected install and local recovery on `ce796359`

On December 13, 2026, the disconnected receiver installed
`tidefs/tidefs@ce79635929f89bddcbdf0e6ef603c3ea9e75faa6`. It checked the test transfer signature,
verified 28 closure paths and the Linux 7.3.8 kernel and module releases,
and refused eight invalid transfer inputs. All three local recovery gates
passed on their first run. This does not qualify release signing, the
clustered carriers, physical power loss or sustained performance.

| Artifact | SHA-256 |
| --- | --- |
| Archive (71,717,656 bytes) | `bd2487096d27f462a5892c1c38876ea14e485cc6f92c4c7bcbd9e862ae3c8ff6` |
| Identical producer and receiver closure manifests | `98c5dd4abcbd8fe752fed6c58214dc86fc0208de051632bbf858a957669041ef` |
| Receiver runtime hash list | `cd0d2ef86d29bd9c2f7a7865d0c1d5f45f807ce83d0f31ab9ae94af93bb54dd5` |
| Local FUSE and ublk recovery | `0d8643723a0d616d951db003a8cc2b64cc69eb33436627b00fc11cd80546c0b5` |
| Native FUSE recovery | `e3980368502a68d0e3e89b0b610911745bc84272d146691e1fb34a9eae94fe94` |
| Native block recovery | `ba54df7d4f0a8ac529e8941f40ad90126336d6e7de1e56b13ad36bee0ef89166` |

<a id="clustered-fuse-recovery-ce796359"></a>

### Clustered FUSE recovery on the same disconnected install

On `tidefs/tidefs@ce79635929f89bddcbdf0e6ef603c3ea9e75faa6`, all six mounted trials passed on Linux
6.8.0-147-generic. Four trials lost two voters after an acknowledged
write, including cuts of each leader slot. The lone voter refused the
first `fsync` with `EIO`. After one voter returned, `fsync` on the same
descriptor confirmed the exact two edits without another write or a root
change. Cold mounts read the exact bytes and returned the grant.

Two more trials withheld a committed growth refusal. The surviving pair
elected a replacement for voter 2 in both trials. The pending read
remained blocked after election until `fsync` resolved the original
result. The file size stayed unchanged. The next overwrite and truncate
received distinct `ENOSPC` decisions. After reopening, all three journals
matched the original operations and the replacement mount returned its
grant. These were process stops, not whole-machine or physical power cuts.

Rocq 9.0.1 checked the exact `FilesystemMount.v`, `FilesystemApply.v`
and quorum model. These cover the bounds on sync rechecks and the
transition from a pending request to a definite space refusal; the
mounted trial checks the actual journals, media and descriptor behavior.
This does not establish a general election deadline or throughput.

| Artifact | SHA-256 |
| --- | --- |
| Recovery log | `a78769b1a3784b29f401cee3aba4e0eec21cf6be8f6844be3b704f1c95a697ed` |
| Trial outcomes | `cf26a182ffe0d3c98fefa4dd3d92ef0fe536c6de0d81d8487c0ed67ff39c0be7` |
| Model assumptions | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |

<a id="clustered-ublk-recovery-ce796359"></a>

### Clustered ublk recovery on the same disconnected install

On `tidefs/tidefs@ce79635929f89bddcbdf0e6ef603c3ea9e75faa6`, the packaged Linux 7.3.8 guests wrote,
flushed and read back 1,024 distinct 4 KiB blocks on real ublk. The
writer returned its grant before all three voter guests were killed.
One voter alone refused a holder without creating a device or managed
socket. After all three original journals reopened, a fresh guest read
all 1,024 exact blocks and the untouched guard, and verified bounds
refusal.

A separate trial isolated two voters after a guard write. The original
direct reader and writer both got `EIO` without changing the read buffer
or issuing another flush. The faulted holder retired its local device
and socket without returning the grant. After restart the new majority
kept that grant and refused a different writer. This verifies fencing,
not recovery of the faulted writer.

Rocq 9.0.1 checked the exact cold replay, committed prefix and aligned
block models. These checks cover selected recovery boundaries, not all
four carriers' durability or administrative contract. This run used the
ordinary transport, not RXE source rejoin or physical power loss; it did
not measure performance against a reference.

| Artifact | SHA-256 |
| --- | --- |
| All-voter cut and readback log | `fe049706b860b35180a1434e577431852f7616e9b47e417d6eab1d4abe4f2766` |
| Minority write and fencing log | `2d782a6f6196b29acff9f6e971a562c00fd7bde3eb140898bec701c24585832f` |
| Model assumptions | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

<a id="clustered-fuse-handback-4468e262"></a>

### Clustered FUSE handback after lost replies on `4468e262`

The disconnected install of `tidefs/tidefs@4468e2625b0ae082fc941fa0720c56a85c3dafd3`
verified 28 store closure paths, refused eight invalid bundle controls, and
passed the default native recovery gates: selected file and ublk recovery
plus corruption refusal, mounted hard-link recovery, and pending ublk
height growth to 2,048 blocks. The transferred kernel was Linux `7.3.8`.
The handback checks used the installed CLI on the QA host's stock Linux
`6.8.0-147-generic`, with a real FUSE mount and three voter processes over
TCP in private network namespaces.

| Scenario | Runs | Observed result |
| --- | ---: | --- |
| Recall committed, reply lost, leader stopped | 2 | The successor majority committed an exact recall in its new term and one release. The holder exited successfully and the next writer read the synced bytes. |
| Release committed, reply lost, leader stopped | 2 | The survivors retained exactly one recall and one release. The holder accepted the already committed release and the next writer read the synced bytes. |
| Leader stopped before handback | 1 | The holder returned the grant through the new majority and the next writer read the synced bytes. |
| Only a minority remained | 1 | Unmount stopped the kernel carrier; the holder reported the exact recall was unconfirmed. The returning process did not claim a release. |
| A write reply was unresolved | 1 | The kernel carrier stopped without recalling the held grant. After restart the next writer was still fenced. |

In these seven arms, the reply-cut harness checks committed histories on
the two survivors and preserves the original holder process until its
unmount result. These are process-loss and reply-loss checks, not a
machine power cut, an RXE check, or a performance result. The Rocq check
covered exact receipt retry, pending-edit exclusion, release acknowledgement,
and worker receipt finality. The mounted checks above exercise those
conditions on the installed binary; the model does not prove Linux unmount
or the delivery of network replies.

Evidence SHA-256:

- Installed CLI: `402222ac73bc9d52aa090bc74804a1d0ec94bad663fb56ce04b8fb00d53ed4a9`
- Signed manifest: `96f86739737f96f57f8be8fb1a133e7b0242faa35ccbc433204e41e4a16a337b`
- Offline install and native recovery transcript: `b40d6be68253b07fdd214e7bbaa315bb467721466d5299a2ce37c9838fff0fb0`
- Seven mounted handback arms: `7cea57e48bc411c9cf6b7c6ce443bc6e24a8620ccb92522ac987801c1393997c`
- Closed proof assumptions: `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996`

#### Cold handback after the holder dies

The same installed CLI passed all four
[holder-loss arms](../clustered-filesystem/README.md#stop-the-holder-before-the-return-reply)
with fixture `tidefs/tidefs@3d0e5f49e568e9956b76c6ab4554d9ef340e3d4d`.
The relay withheld the reply, the fixture killed the original FUSE holder,
and all three voters stopped. Only the two followers restarted.

- **Recall only, twice:** Both voters retained recall at index 6 without a
  release. The replacement mount reported the original holder and grant
  with `recall-requested=true`. Only the refused attempt advanced the
  settled commit index. The test did not reclaim the grant.
- **Release committed, twice:** Both voters retained recall at index 6 and
  one release at index 7. The replacement mounted, read the exact synced
  bytes and returned its own grant without the original holder or leader.

The fixture verified the original synced edit records and member contents.
Rocq checked `closing_does_not_ack` and `unmount_retries_need_exact_receipt`
on the fixture revision without additional assumptions. Restarting the
voters and using FUSE were runtime checks. This was process loss on one QA
host, not physical power loss or permanent removal of a voter.

| Evidence | SHA-256 |
| --- | --- |
| Four holder-loss arms | `13d838fd746c25594daa6c0c79856a45b1734d476a469e28b4cf14e3f9ba8d57` |
| Rocq recheck | `fc55dd986eff87958868474defc06efc80743051407169f9701b7520b6e33b75` |

### Recover a lost truncating open without a retained descriptor

The signed disconnected install of `607a1c87ff905676ca34738318fb0e716b0afcf9`
verified all 28 closure paths and rejected eight invalid bundle controls.
The mixed mirror, native FUSE and native block gates passed with the
packaged Linux 7.3.8 kernel. The same installed CLI then ran three
[clustered FUSE cases](../clustered-filesystem/README.md#lose-the-truncating-open-reply)
on Linux `6.8.0-147-generic`, with three TCP voter processes in a private
mount and network namespace on one QA host. The host `/nix` was masked
by the verified receiver store before running the CLI.

- **Committed:** With no retained file descriptor, `open(O_TRUNC)`
  returned `EIO` after its reply was lost. The mount admitted 64
  sync-only directory descriptors and refused another with `EMFILE`.
  The same descriptor refused `fsync` under minority and resolved the
  pending edit after quorum returned. It never listed names. All three
  journals contained one matching resize. A different holder verified
  the same empty inode after cold restart and returned its grant.
- **Refused, with and without a small offline voter:** A fresh directory
  `fsync` resolved the pending result, but did not make the refused
  truncate succeed. The file kept its original length and bytes; the
  next write returned `ENOSPC`. The small voter replayed seven accepted
  edits and both refusals after missing them. Cold journals agreed, and
  the successor read the exact bytes and returned the grant in both cases.

Rocq rechecked `pending_open_never_serves`, `root_page_needs_two_admissions`,
`recovery_sync_exact` and `pending_no_space_clears_size_fence` in
[FilesystemMount](../../proofs/cluster-delegation/FilesystemMount.v).
These cases do not qualify RXE, clustered block or performance.

| Evidence | SHA-256 |
| --- | --- |
| Installed CLI | `e8d1566ff010074d1ad07784eade10a0d48b19ac69851f0c9104536780606fb3` |
| Signed manifest | `0e970bad97d4ecee04d348b4ffabfde26bc84992395061bdad2cabccdd00fc0c` |
| Disconnected install and native gates | `716666fae4ec3a5b4844cb634b1491602791d4fa9e89e26d69b706d4775af498` |
| Three mounted clustered FUSE cases | `f1d8c4ba3ee70a5c6f63069bb0cddd957eb1aaa6966cc946c60c18a732f909e4` |
| Rocq recheck | `1f14e1957ade8a82dcf3040e5a6282c65547812f4006a92c4b70e3457cf4ca0f` |

### Offline mirror build: clustered handback and minority refusal

The exact signed `tidefs/tidefs@6c4eb1c3` CLI from the
[local mirror install](../sustained-mirror-zvol/README.md#nominate-file-reclaim-before-the-mounted-volume-drain)
passed four clustered FUSE cases on Linux `6.8.0-147-generic`. Three TCP
voters ran in private namespaces on one QA host. The fixture reopened all
three journals and refused wrong, missing, or repeated bootstrap inputs
without changing the members.

- **Lost ticket and withdrawal replies:** The interrupted waiter did not
  mount; a different holder verified the synced bytes.
- **Election before ticket withdrawal:** The new term committed the
  withdrawal. The interrupted caller did not mount and its successor read
  the expected bytes.
- **Election after an unused grant was issued:** The new term committed the
  return of that grant. The interrupted caller did not mount; a different
  holder mounted and read the exact bytes.
- **Minority after issuance:** Neither a return nor a mount was confirmed.
  The restarted pair still reported the original unused grant.

With the same CLI and its packaged Linux `7.3.8` kernel, the clustered
ublk test read all 1,024 exact blocks after a clean holder handback and
restart of all three voter guests. A separate direct write and read returned
`EIO` under minority. The writer retired and a new majority declined a
replacement writer while it still held the original grant.

Rocq rechecked the ticket, committed-prefix, replay and aligned-block
properties. The guest and namespace checks exercise the actual carriers;
they do not test physical loss across hosts, RXE source rejoin or clustered
performance. The same build missed the local matched performance gate.

| Evidence | SHA-256 |
| --- | --- |
| Combined run log | `8c3e3b3df7cefc49cebcb3b40a7dfbdb77f0076b7cba0ca8dadffaed28c66c18` |
| Six carrier log manifest | `784e299cc04aa8a5d9f401992f43e15fd727e8735682452a196ecc50d3df036f` |
| Rocq recheck | `f77af63cdb663d659a1c410d5da580281a4ee7bc8802fc29b003f7997500aa04` |

### Combined install and recovery after the compact mirror change

The signed default install from `tidefs/tidefs@9ea3b7418` verified 28
closure paths and rejected all eight invalid bundle controls. The
packaged Linux `7.3.8` receiver passed the local M2 cut and the native
filesystem and block gates.

The same CLI passed four clustered FUSE handback cases on Linux `6.8`
(lost ticket, interrupted waiter during election, unused grant during
election, and unused-grant retention after minority refusal). On packaged
Linux `7.3.8` with built-in ublk, a successor verified 1,024 blocks after
all three voters restarted. The separate direct minority-write case
refused the write and recovered the original grant with a majority.
These checks do not qualify RXE, expiry, or sustained performance.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `c93b27215ae9059ae1226597f394ab49eca2ca22a8edd7600cc6bf9907c72ed9` |
| Receiver runtime manifest | `350e137471c3aa6d013077e0c46a1a59298b2fa6894a7c1ad5c7bb26d1291583` |
| Offline install and local gates | `c16c4059e13cc9630d0883a0fe81ca722cc68ea7eacf339f31671a693d44281c` |
| Clustered run | `c602778d6e67dbbb79d47443ac54c055e2102f906963878af8dacfe1720ee6e9` |
| Clustered Rocq check | `f77af63cdb663d659a1c410d5da580281a4ee7bc8802fc29b003f7997500aa04` |

### Same-build local gates and live block credential expiry

The default install from `tidefs/tidefs@9ea4042b3b78a26ec1f618e04b3577c7200bf7ff`
used a disposable trusted signer and an empty offline receiver. It verified
28 closure paths, refused all eight invalid bundle controls, and passed the
local M2 cut, native FUSE, and native block gates on packaged Linux `7.3.8`.
The same installed CLI passed the [three live credential expiry runs](../clustered-ublk-cut/README.md#signed-receiver-with-live-credential-expiry)
with built-in ublk. This does not qualify the release signing key, the RXE
rejoin path, or application performance.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `7db5149840dbc65017d576101e155343f56ae71c4baca0e8cde78daa9ce3e7e0` |
| Receiver runtime manifest | `79dab57007db459284891c18071521bdba3bcabdba888474dd9bed5964989a05` |
| Offline install and local gates | `261fa71dee8776d18aadcb4adbf95239800d527891f8aa7fbdebf6f912f8edc5` |

### Same-build election sync and tight mirror recovery

The default install from `tidefs/tidefs@203c9726398109e7f05b2b6946a6f4f5c3c85c12`
verified 28 closure paths, refused all eight invalid bundle controls, and
passed M2, native FUSE, and native block on packaged Linux `7.3.8`. The same
installed CLI passed [clustered FUSE pending sync during election and minority
recovery](../clustered-filesystem/README.md#sync-a-pending-overwrite-during-election)
and [cold rollback after a 64 MiB mixed mirror refusal](../power-cut/README.md#cold-reopen-after-a-refused-file-or-volume-overwrite).
The receiver used a disposable signer. These runs do not qualify the full
mixed workload, RXE, or performance.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `d695d9fe39183d6907627af05bd02f5524b3d01c88a2efd1e6ec44548ff7286b` |
| Receiver runtime manifest | `c024fcfd43c3f233c9828571481bba990261655aad1800dfc2d9c200ff439ed8` |
| Offline install and local gates | `40efd3464101fffb0b29f4d9443d1ee18614d795ee4fc4b351e373ae453e54bc` |
| Combined carrier run | `69db7fb285de5d8488ff6ff40bcd684b411f5045b4a6521f1432e37fb656e9c3` |

### Same-build local gates and tight mirror pressure

The default install from `tidefs/tidefs@ce405c21b34a22226baa6fd716a280d2e733fe56`
verified 28 closure paths and refused all eight invalid bundle controls.
M2, native FUSE and native block passed with packaged Linux `7.3.8`.
The [same installed CLI recovered exactly after a mixed mirror refusal](../power-cut/README.md#cold-reopen-after-a-refused-file-or-volume-overwrite),
but it did not complete the full concurrent workload on two 64 MiB members.
The transfer used a disposable signer. This does not qualify performance,
physical power-loss durability or the clustered carriers on this revision.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `8708f0ca761f3f1835f5a14db46f716a5ae97d3f4c1558d259f513664df7242c` |
| Receiver runtime manifest | `3d54e7bc28cc2c45de2062b7ce755099a6972e7b71538c75f72dafa6024eb7e3` |
| Offline install and local gates | `37b612e8c903d39aa551f2e69661996e01c617c6e06e8b11eaf218f929657327` |

### Local recovery on signed 76cb3a726

The default install from `tidefs/tidefs@76cb3a726093c42ec26f5cb5cee600f5c31ffd8f`
verified 28 closure paths on an empty offline receiver. It refused all eight
invalid bundle controls before import or profile publication and passed the
local M2 cut, native FUSE and native block gates with packaged Linux `7.3.8`.
Fresh guests recovered the selected file bytes and hard link, and verified the
native volume after first-flush loss and block-map growth. The signer was
disposable. This result does not qualify the release signing key, the full
tight-mirror workload, clustered carriers or sustained performance.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `3aecbaf0dba049b8f19be5731068c6e5508eb26054249923590d650fa01f77c1` |
| Receiver runtime manifest | `2fc7be1a1fbd0619eb8c53e3d258f96ba8aedabe8b5c5e02f4275d5c54942f15` |
| Offline install and local gates | `64f90bac7c15a3fdb58f03ca0bc6a738605a7c553af91d4a0519ac0a52056319` |

### Combined administration and recovery on signed 04950727f

The default package from `tidefs/tidefs@04950727fabfcc2a8b1b44a8cf475caa1fbed838` verified 28 closure
paths on an empty offline receiver and refused all eight invalid bundle
controls. With packaged Linux `7.3.8`, M2, native filesystem and native
block passed. Fresh guests recovered the selected file and hard link,
refused corrupt file and volume data, and verified the native volume
after the first-flush cut and block-map growth.

The same installed CLI exercised two more paths on Linux `6.8.0-147`:

- **Clustered FUSE:** After the relay dropped the reply to a committed
  overwrite and the leader stopped, the first `fsync` on the retained
  descriptor succeeded in 1.765 s with two surviving voters. With one
  voter, the first call returned `EIO` in 2.508 s. After restoring a
  majority, the same descriptor confirmed both edits without changing
  the journals or republishing the root. Both arms checked exact cold
  reads and committed grant return. These are individual process cuts.
- **Offline administration:** `dataset list`, `filesystem list`,
  `volume list`, and `volume get` refused missing, blank, and wrong-Pool
  members. Each JSON refusal had no identity, rows, or property value;
  the text diagnostics still worked. `pool export` refused an unused
  input with and without `--force`. Both inputs had unchanged SHA-256
  digests and no claim remained. The exact member passed both listing
  and forced offline export.

Rocq checked profile publication, the quorum requirement and bounded sync
recheck, and offline claim and discovery rules on the tested source.
The model does not prove a Linux mount, physical media flush, or the CLI
report bytes. The disposable signer, untested clustered block path, and
untimed runs do not qualify release signing or performance.

Installed CLI SHA-256: `8c813ff4a2c700be3252c8bf0489c4957ef08d83c3970b3c9a981c21c49e4763`.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `7e8f9dd1ecd98f0b3a68c9fab7eaed169aedb2e05474adb03329d68056706398` |
| Receiver runtime manifest | `b8f99e2a3906f85289abd50804a8c3f2dae9e11b0cce6cb94ec2d4b0709ddf0f` |
| Offline install and local recovery | `0a050609e862fd40aec3e3e9de4b9a175b2782b839f832fc6d5ad2d7dbc92d5a` |
| Signed-transfer Rocq check | `8ebab3bda5cc48bf5e81527ed49d963ceed12b4a3e60077a78b9de66720f4812` |
| Clustered FUSE election and minority | `412697eaaac6afac076d2d30b88fcacaceda4c230f51fc51584e92e3bb0490ff` |
| Clustered FUSE Rocq check | `9e215d4a9e6d350aec987b8f486321c5fa6d837fcd60ab9a11b01ddeb218b98f` |
| Discovery and offline export | `a45b1719a3aea51a889890e11c9f0b01385a98b614d535945a6585cc578ac0cd` |
| Offline administration Rocq check | `f0d9cec63cb915e02927f47398690dba6cdd6fa7b9ffbb644bc79d43775712ef` |

### Local recovery and administration on signed 887aa49cd

On December 13, 2026 UTC, the exact `887aa49cd91dbe4df435fd93f4ed46a80e7bf57e`
package installed into an empty, network-isolated receiver. The receiver
verified 28 store paths and rejected all eight negative controls. Six
failed before import; the two signed substitution controls failed before
profile publication. This run completed the unchanged M2 test that
[timed out on the earlier candidate](../mounted-syncfs-final-barrier/README.md#packaged-kernel-forwarding-and-final-barrier).

| Path | Observed result |
| --- | --- |
| Local M2 | After VM cuts, recovered the acknowledged rename and volume flush. Detected deliberate filesystem and volume corruption and refused unsafe volume use. |
| Native local filesystem | Reopened the exact read-only root after the staged cut and recovered selected bytes and the hard link through FUSE. |
| Native local block | Recovered the exact acknowledged height change after killing the VM at the flush marker, with a pending intent before replay. An alternate writable name was refused. |
| Local mounted `syncfs` | Stock kernel returned zero without forwarding opcode 50; the packaged kernel forwarded it. An injected error at the final member sync returned `EIO` twice and refused later `fsync` and create. Clean and faulted cuts preserved the prior inode and payload; the refused name remained absent. The failed sync did not acknowledge a new durability boundary. |
| Offline administration | Text and JSON discovery refused missing, blank, and wrong-Pool devices. Export with an extra blank device failed with and without `--force`. Export of the exact member succeeded; image digests stayed unchanged and no claim remained. |
| Clustered FUSE on the Linux `6.8.0-147` QA host | With a lost overwrite reply, the first sync succeeded after election (1.758 s). In the minority arm it returned `EIO` (2.508 s); the same descriptor confirmed both edits after quorum returned without republishing them. Both arms recovered exact cold bytes and handed back the grant. |
| Clustered FUSE on the packaged kernel | [Mount-wide sync](../clustered-filesystem/README.md#clustered-syncfs-on-the-signed-packaged-kernel) resolved lost overwrite and rename replies without republication, refused the minority, and recovered exact data and grant handback. |
| Clustered ublk on the packaged kernel | [Held-recall and rejoin remained red](../clustered-ublk-cut/README.md#signed-held-recall-and-rejoin-on-887aa49cd). |

The administration and cluster model checks passed on this revision.
They do not substitute for the actual-carrier results. The VM cuts do not
verify physical power loss, and this run does not qualify performance.

| Artifact | SHA-256 |
| --- | --- |
| Receiver runtime manifest | `5ad774738355fe9ab65add181c230ecda56eb86b85007a2e3582404013fea048` |
| Offline install and local recovery | `53d5ca42364bd2d5d3ea5e8ed278dc762d45444d2f05da662a5c2908ec64b8bb` |
| Local mounted sync and cold checks | `c9d8f64cd75d3c822f83333ca9a5d024a15acca291ba91f9caf0b5a25ff7a1c2` |
| Offline discovery and export | `546e97f6949d47d1eff97ae4cd0b68f510d74aa5de9bb104f179de7d34559fd8` |
| Offline administration Rocq check | `0a87ddb8c741c106db977a7e52191f24cc9b04fee3290c960cad1efa417a6633` |
| Clustered FUSE election | `6789355dac16ff826714841c7863f60771bf2f3d2f4e61fa86c665119c573433` |
| Clustered FUSE minority | `c74d1acd51d5ee973507b0c6ed8e168f3bdf5f8a21f6c605ce32500cd150c343` |
| Cluster Rocq and extracted handoff checks | `1a5e5ea88b7ff9e1749a8abd9403e5284f7a4704ede5420d7fe682009b83d323` |

### Signed receiver after restoring the frame peer sources

On December 13, 2026 UTC, the locked `14130300b` build stopped before
signing: Nix's source filter removed `gateware/frame/peer`, a Cargo
workspace member. The filter repair `e135a92d3` restored both the member
and its files. The locked `tidefs/tidefs@91ba456da24e963a07537bf0e09f1254a6cc554c` build
compiled the frame peer and passed the offline receiver gate.

The empty, network-isolated receiver authenticated the QA signature and
verified 28 store paths and Linux 7.3.8. It rejected six invalid inputs
before import and two signed substitutions before profile publication.
The installed local M2 power-cut and corruption checks passed, as did
native filesystem recovery through FUSE (including the hard link) and
native block recovery of the pending, acknowledged height change.
These checks validate the package repair and local recovery, not
clustered recovery, throughput, or physical power loss.

Separate tests used the same signed CLI. Offline discovery and export
refused missing, blank or wrong-Pool media, and accepted only the exact
member set. With and without `--force`, export left image bytes unchanged
and retained no claim. Clustered FUSE on the Linux `6.8.0-147` QA host
confirmed the pending overwrite on the original descriptor after election
without republishing it. In the minority run the first sync returned
`EIO`; after quorum returned the same descriptor confirmed both edits.
Both FUSE arms checked cold readback and committed grant handback.
Clustered block passed [holder-service renewal](../clustered-ublk-cut/README.md#signed-receiver-with-live-credential-expiry)
and held recall; the [separate rejoin result](../clustered-ublk-cut/README.md#held-recall-and-split-rejoin-on-91ba456da)
remained intermittent. The combined Rocq check does not establish runtime
recovery or elapsed-time bounds.

| Artifact | SHA-256 |
| --- | --- |
| Signed transfer manifest | `a7814d349e5fbb8820fd09a8eec17d187fb38d117de9e296f8186e4d3151d112` |
| Installed receiver runtime manifest | `78635779c84acb8d7f03d7c86944c26435cd3e0c0c4142f18dc23e1e0a702570` |
| Offline install and local recovery log | `9a962ba5b97e3b4007e84a3ef1b57946859eb67d2afbfe9a361927b676aecb02` |
| Offline discovery and export | `60c22ad06b493811283747f27943a773d73c5537a535b75f78de0e5562e1c97d` |
| Clustered FUSE election | `820bd464aeba8c11d5f16d922713919eddd4742dd026ac6332f3d22578c0bb62` |
| Clustered FUSE minority | `0d66f37a865af484a7d937aab972d2428df02e6fd55c98d1f7c4b2d0937c0705` |
| Combined Rocq checks | `b26fd15d765c09270c76b5c388f66e0df7436049944a350d69a19ccc2e927b68` |

### Independent build of the source-filter repair

An independent build of `tidefs/tidefs@e135a92d32423574ac249662385d12a2821d1170` on
December 13, 2026 UTC produced the same installed runtime hashes as the
`91ba456da` receiver. The source revisions differ only in the product
backlog. The signed manifests identify their own revisions and are not
interchangeable.

The producer built the Linux kernel and both native modules separately
from the locked Rust workspace, then combined their registered Nix
outputs before signing the transfer. The disconnected receiver verified
28 store paths, passed all eight refusal controls, and passed the local
M2, FUSE-to-native, and ublk-to-native recovery cases. This run used a QA
signer and VM cuts, not a production signer or physical power removal.

| Artifact | SHA-256 |
| --- | --- |
| Transfer archive | `17366b2ac659777ae364650abcb76776518d8088525c98d5beb4b00ad98de6ab` |
| Signed transfer manifest | `17c5c5b120b1654dd2d5f35afda189eabf3c658fbbec2da4cbeae86fea7de9e2` |
| Installed receiver runtime manifest | `78635779c84acb8d7f03d7c86944c26435cd3e0c0c4142f18dc23e1e0a702570` |
| Offline install and local recovery log | `18d6727ac8e5c5e768ec2ed9b105ec53be235ba4f7ced59caaad66a7cfbbe456` |

### Signed receiver with bounded compact mirror reads

On December 13, 2026 UTC, the exact published revision
`tidefs/tidefs@2001ca6cad48bc1e51466379ae3f103803f38f75` built from GitHub
using the locked workspace and packaged Linux 7.3.8. The disconnected,
empty receiver verified 28 closure paths. It rejected six bad inputs
before import and two signed substitutions before publishing a profile.
The local M2 cuts, FUSE-to-native hardlink recovery and ublk-to-native
block-height replay all passed. The transfer used a QA signer, not a
production release signer. This run does not qualify performance or
clustered recovery.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `443296ceb4fc7ebff759155daabdff849c64ae3a626c91fffcdd7ba9ea43aca3` |
| Signed transfer manifest | `f2c974a8468637c79637b53c77f6db9962ebf3c8bc1475676f2215b090979e53` |
| Receiver runtime manifest | `1a497e6bb4375979b88a8599effd1663f97c1ba4686706ca6900d90560f6d5f5` |
| Offline install and local recovery log | `29dfab2916c2294f7dad6ed6ae41555adb0c022de6302f99094f9a38fed6ff6c` |

### Signed receiver with early mirror inventory handoff

On December 13, 2026 UTC, the locked build of `tidefs/tidefs@37a6ebc6eecadbc561a8bfefa171f703652ad0a4`
passed on a fresh disconnected receiver with packaged Linux 7.3.8.
This revision includes the earlier tight-mirror inventory handoff and
bounded receipt reads. The receiver verified 28 closure paths and
rejected six invalid transfers before import and two signed
substitutions before publishing an installed profile. Local M2 cuts and
corruption checks passed, as did the FUSE-to-native hardlink recovery
and ublk-to-native replay of the acknowledged 2,048-block height case.
This run used the QA signer. It does not qualify the dense 64 MiB churn,
clustered recovery, throughput, or physical power loss.

The exact-revision Rocq check covered `RawCheckpointRetry`,
`RawCheckpointWindow`, `RawCheckpointActivation`, `MirrorReceiptErrorOrder`,
and `RawReceiptScanBatches`. These models check inventory boundaries and
receipt selection under their stated premises, not the package or media.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `b7c0bd057e8309b80f5b97c7aa31ea5b34cb5c88fbfcea322347e9428dbfcb48` |
| Signed transfer manifest | `113be9b68e44690f7634a2533e17ee6306fac55b00ad81a1614a4bf23d4b4358` |
| Receiver runtime manifest | `40b8b43f549cbc16ce0fb4802bfdc6ea3e5a4348a3f9c0f8ec499cae092cbfeb` |
| Offline install and local recovery log | `6d6c2ccd25d8d18dc8da3348c8c506616a30af5a61addc73f5ebac75a1e3932c` |
| Combined Rocq check | `88729f4a11df3157299cb0cd202b8c3bde94005c13cd8ba7406673515f882ad2` |

### Signed receiver with clustered FUSE send-boundary handling

On December 13, 2026 UTC, a locked GitHub build of
`tidefs/tidefs@a4613cc7c6429a9bff610626a9f0983befdb6106` passed installation on a fresh disconnected receiver
with packaged Linux 7.3.8. The receiver verified 28 closure paths,
rejected six invalid transfers before import, and rejected two signed
substitutions before publishing a profile. Local M2 cuts and corruption
checks, FUSE-to-native hardlink recovery, and ublk-to-native replay of
2,048 acknowledged blocks passed. The transfer used the QA signer, not
an official release signer. This checks installation and local recovery,
not the clustered FUSE send boundary or clustered availability.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `b6e0d127990ac08d939f16875f3e8110e0749db0842d1f174e666af9c278bd83` |
| Signed transfer manifest | `db3e1f0c46809369b30b80dfc125de720d4ba32c5ddfe4384313656a31f588a4` |
| Receiver runtime manifest | `f9e8d2fd544565463fa7cb40d23624da3a7c66cedb0afd1ba64bc1e4c60ec53f` |
| Offline install and local recovery log | `4a5828e549056a174a91fca4affd6407c9a7e2c15d0fcf0db63c1d02fccc443d` |

<a id="offline-verified-adac07013"></a>

### Signed receiver with clustered FUSE observation reuse

On December 14, 2026 UTC, a locked GitHub build of
`tidefs/tidefs@adac07013b85d93f20a7b7427e66ddb644feb54e` passed installation on a fresh disconnected
receiver with packaged Linux 7.3.8. The receiver verified 28 closure
paths, refused six invalid transfers before import, and refused two
signed substitutions before publishing a profile. Local VM cuts and
corruption checks passed, including read-only ublk teardown and writable
reattach refusal. FUSE-to-native hardlink recovery and ublk-to-native
replay of the 2,048 acknowledged blocks passed. The same installed CLI
passed the [clustered FUSE reply controls](../clustered-filesystem/README.md#delayed-observation-reply)
on a separate stock FUSE host. The QA signer is not an official release
signer. This run does not qualify clustered block recovery or throughput.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `f57f86ae52a1bb944352fea7c3e859f557530b9799d88f5e08912bad35f3683a` |
| Signed transfer manifest | `6d51167d9a26fa927e85627d4a2cee49a031a262b873b662492807f4705d5876` |
| Receiver runtime manifest | `3c368c1df5c480fadc19772a6620109bd090144b1fedc83b862819e9239e016e` |
| Offline install and local recovery log | `93e82695f4f6f05abf2f987044d886a57bedbd9c362fdf8365f86522acb54a0a` |

<a id="offline-verified-bb73a1a3"></a>

### Signed receiver with standalone mirror FLUSH

On December 14, 2026 UTC, the locked GitHub build of
`tidefs/tidefs@bb73a1a358368306dd2a2bef891abb4b45ff9ce4` passed installation on a fresh disconnected
receiver with packaged Linux 7.3.8. The receiver verified 28 closure
paths and rejected six invalid transfers before import and two signed
substitutions before publishing a profile. Local VM cuts and corruption
checks, FUSE-to-native hardlink recovery, and ublk-to-native replay of
2,048 acknowledged blocks passed. The same CLI passed the [standalone
mirror FLUSH checks](../standalone-volume-read-progress/README.md#signed-deepest-mirror-flush).

On stock Linux `6.8.0-147-generic`, the isolated receiver also checked
JSON and text discovery refusal for missing and blank members and a
wrong Pool name. Ordinary and forced export refused an extra member.
Exact-member discovery and export succeeded. The fixture found no
member-byte change or retained import claim. This is not a retest of
every live administration fix. The transfer used the QA signer, not an
official release signer.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `3ab4f66bf98422431122139d4f22a0de540f38e7f2d70c2c2afce65be3ba56fb` |
| Signed transfer manifest | `61cb81b93295771e6124867f715bdf35a415bb37556d5db1daf17c188fa8fa53` |
| Receiver runtime manifest | `5fc6872e6a2f63db8c18f3d14cfd3b7ec23b7b978e68a73485e8db6c441e0209` |
| Offline install and local recovery | `96e086e1e66777aebc4d9d14a2745a0074afb7f17ca9aa2cd90ee39f9edc6ba0` |
| Discovery and export | `a90b86bd82686420a85d3f808188fd2c043551079dbdc0d741dfe29c4ab58010` |

<a id="offline-verified-b484b22e4"></a>

### Signed receiver with clustered FUSE and TCP block recovery

The disconnected install from `tidefs/tidefs@b484b22e4a5359b69b587bb4527ca8d8bbf0ce62` on December 14,
2026 UTC verified 28 closure paths and rejected all eight invalid
transfers. The local VM passed cut, corruption refusal, native hardlink
recovery and acknowledged 2,048-block replay with packaged Linux 7.3.8.
The same signed CLI passed [clustered FUSE first read after leader
loss](../clustered-filesystem/README.md#independent-signed-first-read-repeat)
and [clustered TCP block recovery](../clustered-ublk-cut/README.md#independent-signed-tcp-writer-and-recovery-checks).

The signer was the QA signer, not an official release signer. This run
does not qualify RXE after source rejoin or sustained performance.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `99840e1572bf8d32e1c475c52776cef5ddecbd0b7452b4b01fe11ff20f33e90b` |
| Signed transfer manifest | `1aad806cc5cd9a0be52e0ec1499b4892618ea64145acf66c9d5835a60a69e110` |
| Receiver runtime manifest | `637ff7bba7c5065cceb2333b17bd35646c024c6ac759e80cbf49951bd6e03dfe` |
| Offline install and local recovery | `f188d76f932737b71d73a1098398d458d3c199107f7526bb86b4449d75eb59e6` |
| Combined Rocq check | `434afd43bf28b23abb09b309c31cde65a6bd317ae62dbcd4f52d2b3b2a41424d` |

<a id="offline-verified-dc0544005"></a>

### Signed receiver with writer grant refusal and paired mirror FLUSH

The disconnected install from `tidefs/tidefs@dc0544005b335dcaaebde87e527f3a2733510373` on December 14,
2026 UTC verified 28 closure paths and rejected all eight invalid
transfers. The local VM passed cut, corruption refusal, native hardlink
recovery and acknowledged 2,048-block replay with packaged Linux 7.3.8.
The same signed CLI passed [late clustered writer refusal and live-opener
handoff](../clustered-ublk-cut/README.md#independent-signed-late-refusal-and-live-opener-checks)
and [deepest ready-pair mirror FLUSH](../standalone-volume-read-progress/README.md#signed-deepest-ready-pair-flush).
The QA signer is not an official release signer.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `8b83e6442a2f1bd9428162495b44e374e76e81fa9455d1cf873ce46e59de5e11` |
| Signed transfer manifest | `ff332d873f3a3e76a78a28289804181ec172f84d5896dd2867d221d4ce1f818f` |
| Receiver runtime manifest | `d5bbe5f182a9546deba7b710c7d20e68b5001cc1f627abfcd5c50c9014f4dc3d` |
| Offline install and local recovery | `bb74eb3c24b2f9f5a7d797912275b35725f3c05e9787616a5c92b7ddddefefd5` |

<a id="offline-verified-963aab361"></a>

### Signed receiver with cold mirror FLUSH, scrub, and clustered checks

The disconnected install from `tidefs/tidefs@963aab361fca198fcb28fe7e83e3770cef7b2255` on December 14,
2026 UTC verified 28 closure paths and rejected all eight invalid
transfers. The local VM passed cut, corruption refusal, native hardlink
recovery and acknowledged 2,048-block replay with packaged Linux 7.3.8.
The same CLI passed [cold ready-pair mirror FLUSH](../standalone-volume-read-progress/README.md#signed-cold-ready-pair-flush),
[live and exported scrub](../snapshot-scrub/README.md#independent-signed-live-and-exported-scrub),
[clustered FUSE first overwrite](../clustered-filesystem/README.md#independent-signed-first-overwrite-repeat),
and [clustered guest socket refusal](../guest-block/README.md#independent-signed-guest-socket-refusal).
The QA signer is not an official release signer. These checks do not
qualify repeated split votes, RXE after source rejoin, or throughput.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `d284c1d258437ec82b1b067017012a648c6e1a795931ba3b83261fcad3a0908d` |
| Signed transfer manifest | `2991d4b9e9d44f98e7491d28d33b0b5c947e0bd621af021c70e2a6fae53735c6` |
| Receiver runtime manifest | `28ed881eb7362ec36c72df81ca895138eac89594066079a9452171bcd20d6925` |
| Offline install and local recovery | `08bf556463ed565577f01ef28e867787b2082b294aa9132ef5670bb1cd8f2abd` |

<a id="offline-verified-333038d3e"></a>

### Signed receiver on the shipped clustered overwrite revision

On December 14, 2026 UTC, the disconnected installer accepted
`tidefs/tidefs@333038d3e8d5162ffca43102ba0fdc1f38df0b32` in an empty store.
It verified 28 closure paths and the Linux 7.3.8 kernel and modules. It
refused six invalid inputs before import and two signed bundles with
inconsistent closure metadata or swapped modules before profile publication.

The local VM recovered the FUSE rename and ublk flush after a guest cut
and refused corrupted reads on both carriers. The native filesystem
reopened the FUSE-selected root and verified file bytes and a hard link.
The native block run cut the VM with index growth pending, replayed it,
and verified all 2,048 4 KiB blocks through ublk. The test did not use an
official release signer, remove hardware power, or measure performance.

| Artifact | SHA-256 |
| --- | --- |
| Install and local recovery log | `89cf9aa31f5cc3926c47b2c6733050aa8580f3ac59f84e9853296ad2349b36a0` |
| Transferred archive (78,133,024 bytes) | `b51e1e24a1a14cfef5edb33897888f3373ee59f9be3d2ba28fa96ae8149e8c3c` |
| Identical producer and receiver closure manifests | `6a8ec0ca2dd9498f0399b5a1c3097896637c8194b180c75d796f8936f0531bb8` |
| Receiver runtime hash list | `d7f1424c6988310c1cf5e92d2054d5143f94dfd7a634e74f87b409d6a434b58e` |

<a id="offline-verified-1e71b0b4"></a>

### Signed install and local recovery on the quorum-update revision

On December 14, 2026 UTC, the disconnected installer accepted
`tidefs/tidefs@1e71b0b4bd89b26e11e96feb09836c8bfbe24993` in an empty store. It
verified 28 closure paths and packaged Linux 7.3.8, refused six invalid
inputs before import, and refused two signed bundles with inconsistent
closure metadata or swapped modules before publishing a profile.

The local VM recovered the FUSE rename and ublk flush after a guest cut
and refused corrupted reads on both carriers. The native filesystem
reopened the selected root with exact file bytes and a hard link. The
native volume replayed pending index growth and verified all 2,048 4 KiB
blocks twice through ublk. The QA signer is not the release signer.
These checks do not qualify read-only replay of native file writes,
cluster recovery, physical power loss, or sustained performance.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `39bd8766dd5f13e0c6cc32acc840f98ebb580637aace74eae3ad20041e909387` |
| Transfer hash list | `c5aa898bcb09e8c0c5377745c1d8ffdffe074b4caccff2cb283a078f277c0a4b` |
| Receiver runtime hash list | `9e45f02bbce7a7de346116ffad202a87b3c6bde335b57fe8f8d631e9ca224915` |
| Install and local recovery log | `e527f5a2679ac80af9082a30bcea690b3ef2ef2104070eef3715fe12e4a0d1d5` |

<a id="offline-verified-0fbbd8279"></a>

### Signed receiver with read-only recovery and voter pre-vote

On December 14, 2026 UTC, a disconnected receiver installed the signed
`tidefs/tidefs@0fbbd8279a31294c41c88012c610487ecd07dd03` build into an
empty Nix store. It verified 28 closure paths and both native modules
against packaged Linux `7.3.8`. Six invalid bundles failed before
import, and two signed bundles with mismatched closure or module outputs
failed before profile publication.

The local FUSE and ublk tests recovered the acknowledged rename and
flush after a whole-guest cut and refused damaged data. The separate
native filesystem tests reopened exact data and a hard link after a cut
before backup selection. Native ublk recovered all 2,048 blocks across
index growth and returned exact bytes on two reads after restart. These
baseline tests do not cover the separate read-only projection fixtures or
clustered elections. The QA signer is not the release signer.

| Artifact | SHA-256 |
| --- | --- |
| Installed TideFS CLI | `4df7a8e9bb0a18ad41adfe62b2ca1a2ac54547b46d60120b51b20d7cdb87aa4b` |
| Disconnected installation and all three local gates | `5d680f8083abacb83512f4688d7e04dab2341bba7103e730dde4d229364c297c` |
| Installed runtime hash list | `c00b6bce07235e8307413fa22cd12c6a3763384f43ee20cbde61834e9a7e4651` |
| FUSE and ublk cut and corruption | `b5ca063ce9c5043922eaacfcb7c1e87eef1e24428bc7f79f520fd0ac818eaa29` |
| Native filesystem cut | `f7c125f61d48f6836c35e9176bf75628e682be8c33910105fd9129ea88ae26ba` |
| Native ublk index-growth cut | `7d4b975a6cc4eb5d5e4a9cfdc5baaf274260deab43582f099df73bf2db210b13` |

<a id="offline-verified-3c99cf487"></a>

### Signed receiver on the shipped mirror reclaim fix

On December 14, 2026, the disconnected receiver installed
`tidefs/tidefs@3c99cf487b3498975773e6dd6a8c1bf051338387` with a QA key,
verified 28 closure paths and both native modules, and exercised local
FUSE, named ublk, native VFS and native block on packaged Linux 7.3.8.
The native block recovery checked 2,048 blocks. The receiver refused
all eight invalid inputs: changed archive, closure and roots; a signed
wrong closure; swapped native modules under a valid signature; missing
signature; wrong signer; and wrong revision.

The same installation also passed [mounted recovery from prepared mirror
stops](../power-cut/README.md#repeat-on-the-exact-shipped-revision) and
[clustered FUSE lost-reply recovery](../clustered-filesystem/README.md#signed-syncfs-lost-reply-repeat-on-3c99cf487).
A QA signature does not establish a release signer or qualify other
administrative operations.

| Artifact | SHA-256 |
| --- | --- |
| Signed manifest | `96f234992b33da2022984fed02c5083cedfb5c267535db557ca414e5c73e7826` |
| Installed CLI | `7bea910b4b2d9713f6dfd988cbe61c8265d753170ac8b5d03a5f3d8f9d36fd80` |
| Packaged kernel | `9ed1256dc154bdec51d9f72f67e0a58ac463c1002cfe88697d7b4503f7cfafed` |
| Offline install and local recovery log | `24812c28857dfdda85ab958c39051ca4beb20372df32011bbd2f7a4487599e07` |

<a id="offline-verified-590993a58"></a>

### Signed receiver and offline rollback on 590993a58

On December 14, 2026, the disconnected receiver installed the published
`tidefs/tidefs@590993a582eb9135213ca00b90f525f3f87f9b10` package and
verified 28 closure paths on Linux 7.3.8. The verifier refused all eight
malformed transfer cases. FUSE and ublk passed the paired guest-loss
checks. Native VFS passed its recovery and handback checks; native block
recovered all 2,048 blocks through mirrored checkpoint height growth.

The installed CLI also passed offline filesystem rollback before and
after publication, and after a successful operator reply. All three
histories recovered exact live and retained sparse bytes, inode identity,
and holes. The offline rollback used disposable loop devices on the QA
host kernel; it is not a physical power-cut test. The installation used
a QA key, not the release signer.

| Artifact | SHA-256 |
| --- | --- |
| Signed manifest | `e682922647f4c589a8e44ea9e6923f57e6e62b89646d75f6bb6dd5f0476e1f06` |
| Installed CLI | `60262d3f9e8333db4c6aec2799d1bbab8b761c02a30833adbf14144bc509b4cb` |
| Packaged kernel | `9ed1256dc154bdec51d9f72f67e0a58ac463c1002cfe88697d7b4503f7cfafed` |
| Offline install and local recovery | `defd30f02e97ea2253fb50d175d4b88746093ebd83aa36af21893ac41d374126` |
| Offline rollback and cut recovery | `6edb29682c284fd81fd81ea6346437a09f6a18237b6453e4eefa2cd86c9c06fd` |
| Rocq and `rocqchk` | `7ee75c350aad0cb8fad679642cd5298d37db89e1865dcfbb3193a8966e7f1bdb` |

### Offline installation and local recovery on 8c4cf41fb

On December 16, 2026, the disconnected QA receiver installed
`tidefs/tidefs@8c4cf41fb5a2624023a02e741cb6273bc9399e54` from an empty
Nix store. It verified all 42 closure paths, including the workspace,
Linux 7.3.8, and both native modules. An unsigned bundle and a QA-signed
bundle for a different revision were refused before import. The candidate
uses a disposable QA signature, not a release signature.

The installed CLI and kernel ran the two-cut emulated NVMe rehearsal. A
wrong scratch target was refused. The reopened filesystem kept its
acknowledged rename, and the volume kept its acknowledged flush through a
second cut during recovery. Deliberate corruption still failed reads and
blocked a writable volume reopen. The retained media hashes were checked
after decompression. Coq and Verus checks, including negative controls,
passed alongside the Rust, Kôika, RTL and file-backed receipt and
publication checks on the same source revision.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `f963309d8576f30c91cc77a044e1a9a6942716981764ad24ead5f00296a6110d` |
| Bundle hash list | `fcf94138f282d7230d426d152d8121b234f243042b7f3270be36a35d7f7df853` |
| Install and receiver checks | `8e97178e21373b2ffbf4977d57ee9580af8733f02b4bbdda495f176a802a7c18` |
| NVMe rehearsal and retained image checks | `4dbe4fafa3fa7b3f104d6f31b390913aa7587bf93f43bb6e81092034373c24b6` |
| Frame and receipt correspondence checks | `f14e2623588947b8986a17c9b1e75ba1d5fea38da8e82033d9d2038da81b0c6d` |

The candidate and evidence are in `tidefs-b851-exact-m7.dOzr3d` in VM 102's
QA scratch store. These results do not cover a physical NVMe power cut or
on-board FPGA operation, and do not qualify an integrated release.

On the same bundle, the FUSE and ublk owner-loss history, native block
recovery and ordinary native VFS histories passed without applying any
fixture patch. The blank and prefix mirror rebuild VM cuts recovered the
same replacement GUID and retained bytes. The disposable loop-device
lifecycle suite also passed. All seven guest histories passed: arm64
virtiofs named write, in-flight reset and pinned-worker replacement; and
x86-64 vhost-user-blk named write, in-flight reset, barrier failure and
selector failure. Each guest test checked cold host readback. The guest
runner used private temporary storage after its first install attempt ran
out of space in the QA host's `/tmp` before boot.

A separate test of the installed CLI on the QA host mounted a nearly full
mirror through FUSE with either durable slot missing. In both runs the
rebuild refused with `ENOSPC` before topology commit. The live file stayed
readable, a fresh create returned `EROFS`, and cold survivor import recovered
the live and retained bytes with the same pending replacement GUID. The
fixture used two 8 MiB data versions on small file-backed members in ext4;
this does not show that rebuild can complete at that capacity or that reads
make progress during every rebuild phase.

| Evidence | SHA-256 |
| --- | --- |
| Host owner loss, native block and native VFS | `84b877f9fdd5c6d657fc53dd146006d7ef20ef1e1619053cf3a4b8be18b7d0a2` |
| Mirror rebuild cuts | `b4d53244c450ca74734ab38142e299c3936975839dc77c83c5741fd451243778` |
| Loop-device lifecycle | `cce6a8c9fabf823cd1983e6774eb4e5b045e0ecd19724fb803ad1cb96e30c168` |
| Virtiofs and vhost-user-blk | `6bfbdc84976afb854017326d350df4fd8bf61d8725be4360f0168d4d250c39be` |
| Near-full FUSE refusal with either slot missing | `844af175f167e0777110274d24020128befeac20ff370263f815901e40b4cb77` |

Twenty-five clustered histories then passed using that same bundle: eight
across FUSE, virtiofs and vhost-user-blk; seven through native block; eight
through native VFS; and two more virtiofs histories with VM voters. The
last two cold-restarted all three voters and retried after cutting the
leader between commit and reply, respectively. The minority cases refused
mutation and the retry did not duplicate it. The tests shared one physical
Proxmox host and did not exercise standalone clustered ublk; they are not
the independent-node fencing gate.

| Evidence | SHA-256 |
| --- | --- |
| Clustered FUSE, virtiofs and vhost-user-blk | `7a48dea4201bf2fd440c93500ecf01325f31d08fca3046e68c735c6bcd3f0e0b` |
| Clustered native VFS and block | `c4f14c531c49204badcf197fbb6405d049edb4fe4edaa5a9b09214d9fa248eb7` |
| Virtiofs VM voter cold restart and lost reply | `39ac20164f09b0ef15346e03e9a1819e4ed2a5dce24b7c5a96f5bc2d35448114` |

### Offline verified 1fe24b6b0

The QA-signed package at `1fe24b6b03d8537da3217c3f689750dc115f1f33`
(tree `b86a7125687dc10ad09e4b949b45e8c5c63fa3f6`) installed in a new
store and database in a disconnected namespace. The receiver verified
42 paths and the Linux 7.3.8 kernel and both matching modules. It refused
an unsigned bundle and a signed bundle requested at a different revision
before importing any path. This was not release signing.

The installed CLI passed the [mirror capacity probe](../missing-mirror-rebuild/README.md#foreground-reads-during-rebuild)
on VM102, host Linux `7.0.0-44-generic`. At 17,792 and 17,920 KiB on raw
loop members, it returned `ENOSPC` before topology commit, kept reads
exact and writes refused on the existing FUSE mount, and recovered the
live and retained bytes and the same pending GUID on cold survivor
import. The 17,920 KiB intact control and the 18,048 KiB rebuild both
passed the 8 KiB durable write and exact cold readback. The regular-file
refusal control also passed. These sizes describe this workload, not
supported minima or a bound on all future writes.

The private QA run is `tidefs-b851-exact-m7.eP53ac`. Verified SHA-256
manifests: `bundle.sha256`
`afbb41693bdcf883f1acc41a1a78af31e5d7231b59808fffea08f0ca8f807e75`,
receiver `checks.sha256`
`39878bb967df7a2967657d52fd92165622c87362b0c41cb3645c0e25fe213d9f`,
and `loop-capacity-fixture/checks.sha256`
`4ce92f66b7dd28e2db05e4a596d10a952f9b57d1b7832e6da15034465fecfd7d`.

The same package passed the two-cut emulated NVMe rehearsal (guest
process killed after the durable acknowledgement and again during
recovery), plus both mirror owner-cut histories (blank replacement and
partial receipt prefix). The exact-source Rocq/Coq and Verus checks,
scheduled Kôika replay and HDL simulations passed. Neither QEMU cut
evidence nor gateware simulation qualifies physical NVMe power loss or
an FPGA board. Verified SHA-256 evidence manifests in the same private
run:

| Directory | SHA-256 of `checks.sha256` |
| --- | --- |
| `recovery` | `a03b4715b5397c061732dd3a0b4e2d5d19cda725e404334bb36b4ce330cfd951` |
| `correspondence` | `e6e1d64100c1491c78ff329926bb5a5a1d90b3b69698091298b006685581f5f1` |
| `mirror-rebuild` | `63ccbbdff6bc14a912f4c0f45139d649a66e1629e75824938c5f745ac14e143f` |

The packaged host FUSE and ublk owner-loss checks and native block and
VFS histories passed. The six loop device-lifecycle histories passed on
packaged Linux 7.3.8, and all seven guest histories passed (three
virtiofs and four vhost-user-blk). These are local/single-host results.

| Directory | SHA-256 of `checks.sha256` |
| --- | --- |
| `host-retry` | `5ec9058273618aa4197ff4d3e4d0663c0c56ce5e5fb065fe6fed6771ed03abb2` |
| `device-lifecycle` | `eb76f9e3478e807d48749a14b58bc415cfcbeb1f5164c3fc6de04ef2deebe45e` |
| `m4-guests` | `a409397ea9fba4f42762a4389439f328007b987b9caadd33af77094b3490a9f4` |

A finer raw-member sweep on the same installed CLI found that the
zero-credit guard is not sufficient. For both missing slots, sizes
17,920, 17,921, 17,922, 17,924 and 17,928 KiB returned a clean
pre-commit refusal and cold survivor recovery retained the live bytes,
snapshot and pending GUID. At 17,936 and 17,952 KiB, both slots instead
reported a committed successor and writable reimport, but the first
8 KiB transfer failed in `write(2)` before either `fsync`. Both prior
versions remained exact on cold reopen. Matched intact mirrors at
those two sizes accepted and recovered that write. Rebuilds at 17,984
and 18,048 KiB accepted and recovered the write from both slots.

| Directory | SHA-256 of `checks.sha256` |
| --- | --- |
| `loop-capacity-sweep` | `79db9a2ce508578f95e6dfe99b9e2b40be09065b4a41dfa40a1eb68730fb7922` |
| `loop-capacity-sweep-intact` | `7dbaa82e18742ad591c43b26dc2d110e81930c6a9b348066b67d41d6704e4789` |

VM102 retains the QA bundle and these checks on its dedicated archive
volume, serial `tidefsqab851`, ext4 UUID
`617d3550-2e2d-4c96-a70a-f6a124497f1f`. If the guest has restarted,
mount that volume before looking for
`qa-1fe24b6b03d8537da3217c3f689750dc115f1f33/archive.sha256`.
The verified archive manifest SHA-256 is
`be32f0b342bb8c36a46e77ff6e0700ccddbe12f8db1b189b56f01f00c5060298`.
The archive includes the QA public key, not a private key. This is
persistent guest storage, not independent retention or a qualification
of physical storage durability.

### Offline verified 8152fcb64

The QA-signed package at `8152fcb64dde1cd586c8a999faeb92c7991e7665`
(tree `629fd828560aceb73db86f91be8c100e9b753a3b`) installed into an empty
store and database in a disconnected namespace. The receiver verified
42 paths and both Linux 7.3.8 modules. It refused unsigned and wrong-revision
installs before importing a path. This is a QA signature, not release signing.

The installed CLI passed the same raw loop sweep on both replacement slots.
At 17,920, 17,921, 17,922, 17,924, 17,928 and 17,936 KiB it refused before
topology selection, kept FUSE direct reads exact and writes refused, and
recovered the live bytes, snapshot bytes, and exact pending GUID and path on
cold survivor import. At 17,952, 17,984 and 18,048 KiB both rebuilt slots
passed the 8 KiB durable write, exact cold readback and scrub. The matched
17,936 and 17,952 KiB intact controls passed. These sizes apply only to the
fixture, not to the minimum size of a writable pool. The same package also
passed the two-cut emulated NVMe recovery test. The tests do not qualify
physical power loss or independent failure domains.

The frame, receipt and publication correspondence check for the exact source
passed. It compared 26 frame comparator cases, four hash traces and five
verifier traces, and replayed the file-backed receipt Join histories against
the software and scheduled Kôika paths. The installed CLI separately passed
both KVM mirror-rebuild cuts: before publishing the replacement and after
sealing a receipt prefix. Recovery selected the same replacement GUID and
verified the retained bytes. These runs did not use an FPGA board.

The same package passed the FUSE and ublk owner-loss, native block recovery,
and native VFS histories, plus all six disposable loop-device lifecycle
histories. All seven guest histories passed with cold host readback: arm64
virtiofs named write, in-flight reset and pinned-worker replacement; and
x86-64 vhost-user-blk named write, in-flight reset, barrier failure and
selector failure.

The packaged Linux kernel and a physical-test initramfs were staged and
checked against the offline installation. To run the four physical boots,
follow [the bench procedure](../power-cut/PHYSICAL.md). Staging did not
touch a physical test device. The test still needs an approved scratch
NVMe, an independent console recorder, and a controller that can cut power
to the test machine and device.

Twenty-five same-host clustered histories passed on this package: eight
across FUSE, virtiofs and vhost-user-blk; seven through native block; eight
through native VFS; and two virtiofs histories with VM voters. The latter
cold-restarted all voters or cut the leader between commit and reply.
The voter-VM run started only after the QA host recovered its required
memory headroom; the first attempt did not start that suite. All nodes
shared one physical host, and standalone clustered ublk was not tested.
These are regression results, not independent-node fencing acceptance.

| Evidence | SHA-256 |
| --- | --- |
| `bundle/manifest` | `cafa43e6215a21ef33e22c0f92fa47e45fb3b9073fa5be697b8823b826a65276` |
| `bundle.sha256` | `b6fbae627ba43004870423f5883a3d8edf7f569670b689c4a1bec6a66a7d037f` |
| Receiver `checks.sha256` | `2b0e1cdc50de4b123373835c0f6fb4d6e0d9bd83fa985b286ef781414ef0ae64` |
| `loop-capacity-sweep/checks.sha256` | `eb678eec57394d55dce231bee1a23ad8dd8fb1e222dbcbc1b8c6467cb6bddd5e` |
| `recovery/checks.sha256` | `ea945834ccb373f0b95371888ce9be538cbfeeec713953f8a27fda4c769d5235` |
| `correspondence/checks.sha256` | `878d2a3dd3db7569e9f479f691145f9176cdaffeab637b15669019d46846c06b` |
| `mirror-rebuild/checks.sha256` | `5103717fd3671f85f8c8f46e6c5be4a2be3d172d5a0508cb5e92ca1144c2d641` |
| `host-retry/checks.sha256` | `24a020f5f3bac73757526f86949fbea7393f95a20976778fba489d79ec0dda48` |
| `device-lifecycle/checks.sha256` | `8bb5304f1caa97971a7d13d321802c8adad160028ffd7e2c46cfbdf1d2022255` |
| `m4-guests/checks.sha256` | `e0b0d8f06e0cdbbf014d960956a194fcd31c1909311ed951c0652cff3faa87be` |
| `physical-boot-stage/checks.sha256` (staging only) | `9d94b0e3e25829d58ed5372a6ede4b974aa1fb3a37c82562b3cbfac625f5e312` |
| `m5-userspace/results.sha256` | `d47f76f55f2dc1bf84e228b58c804376d9cf21eaef410f919c6c3928c3a68fac` |
| `m5-native/results.sha256` | `d4bc0f9cbf322206446454f8bc1f3272dfe5b4a629e3029d8c0532290d0e6d40` |
| `m5-virtiofs-voter-vms/checks.sha256` | `045bce19a517580c87e1c38688990c336ec6b6ba45baac0a3ce5e91164044a70` |
| `local-and-cluster.sha256` | `080790ea94371da88fb3f27e42f91cb1c96bdbd4d38385866599b0ebb1cfdb34` |

The bundle and verifier are on the VM102 QA archive volume described above,
under `exact-candidate-8152fcb.j99uoP`. No QA private key is in the archive.

<a id="offline-verified-86a8e9fb4"></a>

### Offline verified 86a8e9fb4

The QA-signed package at `86a8e9fb472e46ebfdadec066260fbef4f04e662`
(tree `c383bb18152cbafab9c1b8995c3d9f53b7de51b3`) installed into an empty
Nix store with networking disconnected. The receiver checked 42 closure
paths on Linux 7.3.8, reproduced the workspace export byte for byte, and
refused both the unsigned bundle and a valid bundle for a different
requested revision before importing paths. The QA signature is not an
operator release signature. The rebuild and receiver ran in the same
Proxmox guest, not on independent operator hosts.

The installed FUSE raw-loop sweep passed all 20 rows. Both replacement
slots stayed pending at 17,936 KiB per member and preserved the live and
snapshot bytes; both passed an 8 KiB write, file and directory `fsync`,
exact cold readback and scrub at 17,952 KiB. Intact mirrors passed at both
sizes. This corrects the `16d9e80c5` result that selected a replacement at
17,936 KiB and then returned `ENOSPC` on the first write.

The installed grant replay passed cuts immediately before and immediately
after the first inventory selector became durable. Each run killed the
whole QEMU guest, checked the exact read-only survivor and original
replacement binding, and retried the same replacement. A second guest
cut followed the resumed FUSE and ublk writes. Cold readback matched both
8 MiB files and 63 acknowledged 1 MiB volume blocks, with no grant balance
remaining. The separate emulated NVMe recovery also passed cuts after
acknowledgement and during recovery. Neither test removes physical NVMe
power. The exact physical boot bundle was staged but not booted.

Evidence in the guest QA archive, `exact-candidate-86a8e9fb.RRiKnK`:

| File | SHA-256 |
| --- | --- |
| `bundle/manifest` | `9f1110b7c24357e9ab4a2b0c90c912054d0bc6eefb76e7a461bb1757b02a6169` |
| `bundle.sha256` | `2cc9d86229fb903026bb2041aa3323ac9c6db246375785f48b3745d55b1ad43b` |
| `checks.sha256` | `d8c44e539f87f55476e1295bfe03a8300d95006a955bd5d33b584af571705a23` |
| `loop-capacity-sweep/checks.sha256` | `dc71afeec5e46f41d27134d0c1b6fd86bb5226e577963f5bbb3a4510eeae0458` |
| `grant-before-selector/checks.sha256` | `80801b598d02c4ae315dfcd9dd12414203d4f776ed2d82bad25d5ee2a1968b90` |
| `grant-selector-cut/checks.sha256` | `70ec21db72f40249dafc8bc494bb1adf412063894dcefb6b7e936ddcc5ef0415` |
| `recovery/checks.sha256` | `558bef8bf491ad5143bf1da61c4ff152f65ddf215e57e4a651af80dc7e573a08` |
| `physical-boot-stage/checks.sha256` | `a875042fa47cd6568a44d363b2497b04ee653b2e9beb23d7f8579df2ec81046e` |

The exact same install passed software frame, receipt and publication
correspondence and the missing-mirror blank and prefix recovery controls.
Host FUSE and ublk owner loss, the native block and VFS checks, and all
seven guest virtiofs and vhost-user-blk histories passed. In the first
raw-loop lifecycle run, the isolated adjacent-replacement row stopped
before replacement: one unmount got a retryable `owner_busy` refusal
before detach. Both full-matrix repetitions passed on that attempt. On
an unchanged rerun, all six single rows and both full matrices passed.
The failed attempt is retained; the fixture still assumes the first
unmount will be admitted. The product intentionally [refuses busy
unmount before detach](../local-read-progress/README.md#refuse-local-filesystem-unmount-before-detaching-a-busy-carrier).

| File | SHA-256 |
| --- | --- |
| `correspondence/checks.sha256` | `af02c37ac83dc2cbc7e0cdca1801c26403b271ab1458e7128aad36e1c4dddb04` |
| `mirror-rebuild/checks.sha256` | `b19df816c0c2c5f960e44205396c0339e8acdc4dd2758a4ff86a83320375dcc3` |
| `host-retry/checks.sha256` | `e7704447b334baf10da91792d86decddd7892c60d8cf2fd1267b5496f7699384` |
| `failed-lifecycle-first-attempt.sha256` (verify from `lifecycle-retry-previous`) | `ae93473c772f8c6e7e793f9d6d37864639714286926e342835bf0fab1ce73c9e` |
| `device-lifecycle/checks.sha256` | `30c22dea5ba37566d6b975aa4cc949ed8b5c1d7e40ac523600dbc7c602ef703c` |
| `m4-guests/checks.sha256` | `010f1a1261d157ad11978bf149d989702184a52e293828e9ec6f6304ba0fcb30` |

The corrected lifecycle fixture in `d90a950b3` also passed against the
same installed CLI and kernel. All six individual rows and both full
matrices passed; the adjacent replacement row received and retried a
real typed `owner_busy` on the same mount.

The installed clustered FUSE, virtiofs, guest block, native block and
native VFS runs passed on this candidate. The separate mixed x86-64 and
Arm64 virtiofs run passed both cold convergence and exact retry after the
leader was killed before forwarding its protected edit reply. The three
voters ran on one authorized QA host. These runs do not establish
independent failure domains or standalone clustered ublk acceptance.

| File | SHA-256 |
| --- | --- |
| `lifecycle-admission-fixture/checks.sha256` | `9fafb38d67cb276929c616307e64456c4d07bb0019dc6ddf89f552f7825d066b` |
| `m5-userspace/results.sha256` | `145affdef26437bd6e9e12677d257237b1b6add7eb0e78014c337ce37b581054` |
| `m5-native/results.sha256` | `f29775a18d71ddd624e024d7fc6ac16b485bd55b5ab8b6d165e45cb0d04230a3` |
| `m5-virtiofs-voter-vms/checks.sha256` | `143ac60b995960c6bb4856a65592dd094cba434195ea13a8f5ae624165eb2b13` |

Release is still blocked on foreground read continuity during rebuild.
A separate unstripped development CLI built from the same source code
confirmed that no direct read completes and no fresh open and checked
read finishes while receipt publication, live-root reconciliation or
fallback-root rotation is held. All three are still red; 125 checked
reads completed during the payload-sync control. The development build
is not the installed binary and does not qualify any installed row. See
[the hold fixture](../missing-mirror-rebuild/README.md#foreground-reads-during-rebuild).
Its evidence manifest (`rebuild-phase-baseline/checks.sha256`) hashes to
`fe26036052c841364c19264a18c18de1aa77f3ee6cdb3284d51b5ca4c89eae07`.


### Offline verified d485cb1ea

Revision `d485cb1ea2f551a7b7a94192413999b849e50183`, tree
`c791290f930378ab4938b611b1e8926235828532`, built the exact workspace and
native outputs without a source overlay. The disconnected receiver started
with an empty store and imported 42 paths from the QA-signed bundle. It
refused unsigned and wrong-revision bundles before import. Native module
vermagic matched Linux 7.3.8, and a fresh export of the installed workspace
closure matched the producer byte for byte. The QA key does not qualify
production signing or an independent rebuild.

The exact installed CLI on the authorized Linux 7.0.0-44 guest passed the
blank, receipt-prefix, selector-before and selector-after FUSE owner cuts.
Each retry kept the pending replacement GUID and preserved the live file,
retained snapshot and a new durable write after cold import. All 20
loop-backed near-full rows passed. This does not substitute for a power cut.
In matched holds using both installed CLIs, `86a8e9fb4` stalled both readers
through receipt, live-root and fallback-root preparation; `d485cb1ea`
completed 125 direct reads and a fresh lookup/open/read in each. Neither
reader completed during the held fallback selector write; both returned
exact bytes after release.

The paced gate is still red. On the same guest, with the same warm-up,
16 KiB direct reads, a 2 ms offered period, 128 MiB regular-file members
and a retained 8 MiB snapshot, the longest read in each of three loaded
runs was **422–433 ms** on `86a8e9fb4` and **544–545 ms** on `d485cb1ea`.
Request-to-first-durable-write moved from **874–875 ms** to **1025–1027 ms**.
This comparison is between two integrated bundles, not an isolated patch
benchmark or parity result. A separate trace on the installed `d485cb1ea`
binary captured the slow read entering during the ~12 ms construction of
the first detached view. It missed admission and returned only after the
owner released the rebuild turn. Four fallback re-arms separately spent
~25 ms each authenticating and loading the mounted namespace again. The
trace distinguishes these windows from the selector writes; the hold
results alone do not account for the regression.

| Guest artifact | SHA-256 |
| --- | --- |
| `bundle.sha256` | `eddd1e7ce4266c5cf907cda3d0f8d465889dfb3f682e8797c8628751c663952a` |
| Disconnected install `checks.sha256` | `dbce43a9009d2606dd3b6a33ca37f0e203bceeb46bcd6593897440a5348cc2c0` |
| `installed-mirror/checks.sha256` | `dd7f95460c2e08f39540deaae0f16d0d4ff6d91cbbe7f5bf03ae8015280a663f` |
| `loop-capacity-sweep/checks.sha256` | `a1cb9a2448c778078a92c1dea57d1090f3b2e46a4c69233c5a4db6797e470e2a` |
| Matched baseline `previous/checks.sha256` | `99b9f224988f7fc20127c0d678d0b5380c182ed087c6e24b1fafc80c9817781c` |
| Matched revision `selected/checks.sha256` | `4e0e3325ce36489a14f38da21cbee8e5e25ec26f1f61d113f2ed6fb7ff681307` |
| Installed uprobe trace `checks.sha256` | `26d9522f12438aa7127063fbf5725cc989d162ba3624f24c64dcabcf744d5520` |

An earlier matched hold attempt placed its interposer on a no-exec archive;
its hooks could not load and those holds are not evidence. The reported
matched retry built and loaded the same interposer from executable private
scratch. All installed tests used their respective selected bundle; no
replacement CLI was linked or substituted. This is not M1–M7 acceptance.


<a id="offline-verified-96076eebf"></a>

### Offline-verified `96076eebf`

Revision `96076eebf7779fa20b151a646e19c9b90061412c`, tree
`5c2098ca0f78b6091105d6c1b97cf541c8c1359b`: the exact native and workspace
outputs installed into an empty disconnected Nix receiver (42 paths, Linux
7.3.8). The QA signature passed; unsigned and wrong-revision bundles were
refused before import. The receiver re-exported the workspace byte-for-byte.
This was a QA install, not independent release signing or qualification.

Three matched loaded FUSE rebuilds per package on Linux 7.0.0-44 gave:

| Package | Longest 16 KiB read | First new durable write |
| --- | ---: | ---: |
| `86a8e9fb4` | 434–435 ms | 874–927 ms |
| `d485cb1ea` | 544–547 ms | 1025–1026 ms |
| `96076eebf` | 40–41 ms | 1024–1027 ms |

Both earlier packages waited until the rebuild returned when a direct
read and a fresh open entered during selector exclusion. The new package
also excluded reads until selector release, then returned exact bytes for
both requests before the following dependency hold released. Receipt and
root preparation each completed 125 paced reads during their holds.
The longest-read regression is fixed in this workload. The first durable
write is still slower than the pre-fix baseline, and these are TideFS
comparisons, not the equal-durability OpenZFS gate.

On the exact package, the 20-row raw-loop capacity sweep passed. The two
inventory-selector QEMU cuts passed with the same pending replacement
GUID and exact retained file and block contents after the recovery cut.
The NVMe rehearsal also passed both VM kills. These are not physical power
cuts. The separate canonical-receipt selector VM test did not reach its
cut marker on the first attempt, so it supplied no cut evidence.

| Guest artifact | SHA-256 |
| --- | --- |
| `bundle.sha256` | `442285fed11c996e6849770347aa0e10d3bd9181b521c877760e6e3ef777f426` |
| `checks.sha256` (offline install) | `5709e25f81eee1586982696d8253ce8bd59adc684ef01b553dc489efb91ddb73` |
| `installed-matched-handoff/baseline/checks.sha256` | `95d8f577e76cedf0a57856d8b5f9a518a4c58a1585bb5bcc6e9a52f350a081c5` |
| `installed-matched-handoff/previous/checks.sha256` | `f1d422103398f28664dcb4f64753444889884ff6d6da4003776566a4444fc78b` |
| `installed-matched-handoff/selected/checks.sha256` | `0f35ad84b7a1e100f0b37bcec31c3f87ad5aeb4e3a6e8918741ef5c040f6fe10` |
| `loop-capacity-sweep/checks.sha256` | `0b899756718e1a72a34e7e2e4475c7336adeaddb233179aefb86b840d01fa380` |
| `grant-before-selector-retry/checks.sha256` | `259735eb02c8c90db7e7cb47da2fcb612ea48dd7dc8b821b2ad0f34ebc87f06b` |
| `grant-selector-cut/checks.sha256` | `345f19d08c9ef340c641a28c28e9b872331c9d5cc4d8fcffa6c288cab7f09b77` |
| `recovery/checks.sha256` | `38febc11988dd5dd6f8e377b7516f05bee6ac59f32648e1be24eebe014116a73` |

#### Cumulative guest checks on the same package

On December 16, 2026 UTC, the same offline package passed the M2 frame,
receipt and publication correspondence suite, the host owner-loss and
native block/VFS suites, the mounted mirror and ordinary device lifecycle
suites, and all seven M4 virtiofs/guest-block rows. These runs verified
the installed runtime identities before exercising the carriers.

The canonical-receipt selector VM fixture retry did reach each cut marker:
just before the first receipt-choice write in fallback root publication
and just after the first normal selector reached `fdatasync`. Each marker
triggered SIGKILL of the whole QEMU process. On cold retry the prior live
bytes and pending replacement GUID survived, the wrong target was refused
without changes, the same GUID completed the rebuild, and a fresh reopen
verified the live and retained contents. These are separate from the
raw-inventory grant cuts and the host process cuts. A separate two-cut
run on this package repeated the first durable normal-selector cut,
then killed the whole VM after the first selector sync inside
`resume_missing_member_reconciled_root`. The pending GUID survived both
cuts; a third boot completed that same replacement and a fresh reopen
verified the live and retained contents. The same two-cut sequence passed
for the other missing-member slot, with the fixture checking the durable
member index during the first cut, the repair cut and the final retry.
Neither run was a physical NVMe power cut.

| Guest artifact | SHA-256 |
| --- | --- |
| `correspondence/checks.sha256` | `334a1332586ae70975c328c7a5573403a6ae9250e1fca158f13ae5cfba4ab27e` |
| `host-retry-again/checks.sha256` | `1027fd33909864a97e3cbe05fc4fd8eed6ade535665afdf18bcf6d10b77cc6c8` |
| `mirror-rebuild/checks.sha256` | `0d26068ed9cfedf593f90dd65d97f9f13262fa7f3b15e535907a2fc71aeb7f44` |
| `device-lifecycle/checks.sha256` | `2cb754fade8e4a1281115df31c03d47cd9add829be172b975dbaef23f241235b` |
| `m4-guests/checks.sha256` | `0062ec10987e1a57a12eff6af4a5ff53bdbb1e9308e980c71c670fc8eb84b9c6` |
| `canonical-selector-vm-retry/checks.sha256` | `b59b833e060e30f847963a533ba2d8a4b3ef1024edbe730a45768bfd7921c26d` |
| `canonical-repair-vm/checks.sha256` | `ad2584fa4e2d609b3b01d4d07dfb81366f5c7820b661f695bb09b0b5e86a7449` |
| `canonical-repair-vm-first-slot/checks.sha256` | `481abcbb4a02e1365a68b6a7e0a9172bdce55a0566816eef273b1190f676492b` |

#### Same-host clustered carriers

On December 16–17, 2026 UTC, this package passed the same-host M5 fixture
sequence: FUSE voter warm-reply cut and minority refusal; virtiofs retry,
recall and lost reply; guest block receipt-leader cut and minority refusal;
native block handoff, denial, holder loss and recall; native VFS mounted,
staged and cold owner/recall paths; and cold and retry virtiofs with nested
voters. The guests ran on one Proxmox Linux guest. They do not qualify
quorum fencing or durability across independent power and data domains.

| Guest artifact | SHA-256 |
| --- | --- |
| `m5-userspace/results.sha256` | `917d0454bfd351bf6e28f4d1f88a15f0b869d856c78a639b3b913e72a9fd90ba` |
| `m5-native/results.sha256` | `8ba85f6e15d7c76ad34061d0a6b1799b9fe616ad44ab20c9f5063ab369da47aa` |
| `m5-virtiofs-voter-vms/checks.sha256` | `3cbbbcff206585ac76093c34a43971f616474c65e4e58b1c1366e84e195f7d96` |

<a id="offline-verified-db0f1a7c"></a>

### Offline-verified `db0f1a7c`

Revision `db0f1a7cbec1658c347fe6dd6c34823ee896af5a`, tree
`69db92b62d57166b37cb4884d36fd97d34228946`, installed into an empty,
network-isolated Nix store on December 17, 2026 UTC. The bundle carried
42 paths and the Linux 7.3.8 kernel and modules. The receiver verified the
QA signature, refused unsigned and wrong-revision inputs before import,
and re-exported the workspace byte-for-byte. This package includes
[reuse of the fallback publisher's checked view](../../docs/design/locking-audit-maintenance-and-control.md#reuse-the-fallback-publishers-checked-view).
The receiver did not substitute a development binary.

The 20-row raw-loop capacity sweep passed. In the before- and after-first
raw inventory selector rows, the VM cuts left the prior acknowledged data
intact. Recovery retried the same replacement GUID and verified the rebuilt
pair and the retained file and volume data. Separate canonical-receipt cuts
ran before and after the first selector, then with a second VM kill during
selector repair for each missing-member slot. Cold retry refused the wrong
target without modifying it, completed the pending replacement on the
same GUID, and verified the live and retained contents on a fresh open.
The emulated-NVMe two-cut rehearsal also passed. All seven manifests below
are from this install; none is a physical power-cut result.

| Guest artifact | SHA-256 |
| --- | --- |
| `bundle.sha256` | `20fa12f8ad957459ae5cf1e8a858eae5cc4b4f4dd260fada3cebbef195fe7a73` |
| `checks.sha256` (offline install) | `d17864be34b168d47d7f8d47730cf645893fa7cd59627c7951ddc80d3805421a` |
| `loop-capacity-sweep/checks.sha256` | `95b2560a6e720052babca4b790440849958225057b94dafaeb0bbfd6e66844a0` |
| `grant-selector-cut/checks.sha256` | `86fe8acaa8e73d702b23caecbc4237703a06c52125a9e35f17061c6dd3cccce6` |
| `grant-before-selector-retry/checks.sha256` | `5af798d90f07226af0c8269396aa9e43b3cacd21230dbbd1dc095fcc5b06aeb3` |
| `canonical-selector-vm-retry/checks.sha256` | `18b61d7abdb5b67328b4cc95f8ec158271e4687b926b126df06c757005ffd651` |
| `canonical-repair-vm/checks.sha256` | `00a634865619a07b4e1154c735db2936690c7af39b050e9e5bb8611c4c4d964c` |
| `canonical-repair-vm-first-slot/checks.sha256` | `2234cbfad6ddd46d46c51016412c91abb101280a0330a27904799fe802448ba1` |
| `recovery/checks.sha256` | `54a4fa3dc22e1c4ddea778bb6f5bdceadd6de63c54374797b13280a387ecb724` |

#### Correspondence and carrier checks on the same package

On December 17, 2026 UTC, the installed package passed the frame, receipt
and publication correspondence checks, including extracted Kôika, clocked
RTL and the scheduled replay against file-backed receipts. Host owner-loss,
native block and VFS, mounted mirror rebuild, and ordinary device lifecycle
also passed. All seven M4 virtiofs and guest-block rows passed: named and
pinned attachment, reset, in-flight loss, failed barrier and failed selector.
The RTL checks did not run on a physical card.

The FUSE handoff fixture used the same harness files, 128 MiB raw members
and Linux 7.0.0-44 as the earlier installed `96076eebf` run. In three
loaded rows per package, the first new durable write came at 924–926 ms
from rebuild start, versus 1024–1027 ms before. The per-row p99 of exact
16 KiB direct reads was 12.2–12.4 ms versus 26.4–26.7 ms. Two runs had
maxima of 34.4 and 37.7 ms; the third had one 207.1 ms read during
rebuild, versus 40.5–41.3 ms maxima in the earlier runs. The runs were
not interleaved, and the long read's cause was not measured. This does
not establish a bound on read stalls. With the new package, receipt,
live-root and fallback-root holds each let 125 exact paced reads and a
fresh open and read complete. Reads stayed excluded during the selector
hold. In the separate re-arm check, one read that entered during that
hold completed before the following hold released.

The same-host M5 sequence passed on the same install: FUSE voter warm-reply
loss and minority refusal; virtiofs retry, recall and lost reply; guest
block receipt-leader loss and minority refusal; native block handoff,
refusal, holder loss and recall; native VFS mounted, staged and cold
owner/recall paths; and cold and retry virtiofs with nested voters. These
runs do not establish fencing across independent hosts or power domains.

| Guest artifact | SHA-256 |
| --- | --- |
| `correspondence/checks.sha256` | `549e753dda70cc1204730bd349c03f0169552fceec438dfbcfdcc72d411a19d2` |
| `host-retry-again/checks.sha256` | `8c5fe2e5122bb0fe5b7c78ca15722c5c159f66de798699df4a1eb877bdc2868d` |
| `mirror-rebuild/checks.sha256` | `f4dc65fc91df1117ba6f2400fa58604c3eb88b8ea31c4b1859e4d3eaceebb0b1` |
| `device-lifecycle/checks.sha256` | `13d1c9e4fdebcd159bc12ff7cf0cd583302ecd0dd8f2ce49e6ebec91a8a00b3f` |
| `m4-guests/checks.sha256` | `afed40b6ef550e8671d0c9b8c16e32ade466688fb9874fc30f42a5de6d3ec7ef` |
| `installed-matched-handoff/selected/checks.sha256` | `25d38ecf12fc9b88a346fdf7a0a4f7a3928dbc4cdece0d53bddee004bb8365ae` |
| `m5-userspace/results.sha256` | `60eb4c7372c62cce516095bf2dad9e29245ba2bcecc6c3276315b6c84da93b7a` |
| `m5-native/results.sha256` | `b8e11f217fb612cfe7718bbe7d6f3294791eac26a5ee4ec6c368e272afdfc7c8` |
| `m5-virtiofs-voter-vms/checks.sha256` | `040c4a50fe49e1ca14db80e7764090f855b659847161ac40bcda57780e384282` |

A separate clustered ublk run booted packaged Linux 7.3.8 with built-in
ublk. After a clean writer handback, it killed all three voter guests.
A lone voter refused a device; after the original journals reopened, a
fresh holder verified all 1,024 written blocks, the untouched guard and
bounds refusal. With two voters isolated in a separate run, the current
holder got `EIO` for both direct read and write. It retired locally;
the restored quorum kept the old grant and refused a new writer. These
were TCP runs in one failure domain, not RXE or physical fencing.
Manifest SHA-256:
`1bb54d6d5a1bfa9448b8ea8057618229e4430602e734516a794dab0fdee0293b`.

The [matched sustained OpenZFS comparison](../sustained-mirror-zvol/README.md#exact-installed-db0f1a7c-on-stock-linux-70)
passed all six cold readbacks, but failed both performance metrics.
This records QA evidence on a historical `master` revision, not
independent release signing or M1–M7 acceptance.

<a id="offline-verified-f2dbb3d08"></a>

### Offline-verified `f2dbb3d08`

On December 17, 2026 UTC, a disconnected receiver installed revision
`f2dbb3d087f543ca0af2a87469bb53719b3b0fff`, tree
`52aa4f1c1c014a7c4e8372928a9acd13d6d66237`, in an empty Nix store. It
verified the QA signature, all 42 closure paths, and both modules for
Linux 7.3.8. Unsigned and wrong-revision inputs were refused before import.
The receiver reconstructed the workspace export byte for byte. The
installed CLI SHA-256 was
`75de00da30d9520ac5f8b2bd56dd59fce070bf78f106ec9b4a74a5b638382257`.

The 20-row raw-loop capacity sweep passed. Both raw inventory selector
recovery tests reused the retained seed survivor, then ran the cut, retry
and exact readback on this installation. The canonical selector fixture
cut before and after the first selector, and both missing-member slots
passed separate second cuts during repair. Cold retries preserved the
replacement GUID and verified live and retained contents. The first
canonical harness attempt stopped before starting QEMU because the
runner was not staged. Its log is retained separately; it is not a cut
or a product failure.

The emulated-NVMe rehearsal verified wrong scratch targets leave media
unchanged, recovered the acknowledged replacement and volume after both
VM cuts, and refused corrupted data through FUSE and ublk. The pinned
software/circuit correspondence suite passed, including 186 frame cases,
3,424 sampled beats, 24 complete RTL hashes, 29 LiteDRAM transactions and
file-backed receipt replay against extracted Kôika. These results do not
qualify physical NVMe power loss, DMA, or a real FPGA. The QA signature is
not release signing or a second operator's reproduction.

| Guest artifact | SHA-256 |
| --- | --- |
| `bundle.sha256` | `1f3283257dad480c0064db29413956a909f1c3f5178c8adccdf564f8845a4bfe` |
| `checks.sha256` (offline install) | `c7dceac62d2a06fb7ab58d7f432ad51d1915faea5f83d3a2ea117d11be77f4cf` |
| `loop-capacity-sweep/checks.sha256` | `d0ed7d45ca08a7e266b4b4d19450ace0e827ab10ce7ad0cfea5e0085432cc786` |
| `grant-selector-cut/checks.sha256` | `67f6b7e9547908ca76d1f5b66fe0e05c91cceaa7ea579d36fd3bb0f7fa52044c` |
| `grant-before-selector-retry/checks.sha256` | `28ebdc0153345a5c257cd7448b56aae6bb9d6b32945effb690c50e037276fcd4` |
| `canonical-selector-vm-retry/checks.sha256` | `187600a863bec1e37b581e3789376cb5591d7445215f200d69aab669c46fb780` |
| `canonical-repair-vm/checks.sha256` | `ca289ae027defbe329bdcf8049efd8528503e0d7ecf7b3506385342106920ef0` |
| `canonical-repair-vm-first-slot/checks.sha256` | `0b5e93dc2cb3e2764b4a2314e077a5b66e3d87fc00daf0ed3b45020bac0ca3a1` |
| `harness-missing-fixture/checks.sha256` | `7c8ce290e8d315250f0f7d3fddce2145c2bd904ddfbcf27caf518c1d4a011f66` |
| `recovery/checks.sha256` | `db11aaed651c7e38f4ff832dd108e854171b0b5dcd10867d3ba9e763f8744b9c` |
| `correspondence/checks.sha256` | `6347889dad1f86ac399e6ca47f7f5c4d06b06dc71117734b66b799362b38d2b4` |

#### Local host and guest carriers on the same package

Owner loss, native block and native VFS passed with the installed package.
Mounted rebuild passed for blank replacement, retained prefix and cuts
on both sides of selection. The lifecycle guest passed six base rows and
both capacity matrix rows. All seven M4 rows passed: three virtiofs rows
(named cut, named reset and pinned reset), and four vhost-user-blk rows
(normal handback, in-flight loss, failed barrier and failed selector).
The failed barrier and selector returned `EIO` and the cold checks saw
the expected selected state. These were isolated guest tests.

In the three loaded FUSE handoff rows, first durable write came at
974.8–975.3 ms from rebuild start. Exact paced 16 KiB direct reads had
p99 of 12.26–12.62 ms. The maxima were 39.2, 39.9 and 157.3 ms; this is
not a bound on read stalls or a causally matched revision comparison.
The receipt, live-root and fallback-root holds each let 125 paced reads
and a fresh open and read complete. Reads stayed excluded during the
selector hold. In the rearm test, 251 reads entered after the selector
hold and completed before the next hold released.

The physical boot input receipt binds the tested emulated-NVMe initramfs
(`966b3587746fda4ce6abca4a1a71b2c1af676f8e6877068c509ef67cf94d91df`)
to the exact CLI, its source boot script and matching BusyBox. Pair it
with the installed kernel using the [physical bench procedure](../power-cut/PHYSICAL.md).
No scratch disk has been prepared on a physical bench and no physical
power loss has been observed.

| Guest artifact | SHA-256 |
| --- | --- |
| `host-retry-again/checks.sha256` | `a291605c26d59c161ea53503846e70b9fe203c8305fea00b67eb8784a45cf9b4` |
| `mirror-rebuild/checks.sha256` | `7cbab919c2a9a7693e202bd2d5732723cfbb18c9d6cf436d14441654fb079208` |
| `device-lifecycle/checks.sha256` | `53e636b2f435d10506f09fcecef8af9e76544511c65b60a24329ac2f2c273265` |
| `m4-guests/checks.sha256` | `d0ed96f3467b9b0869cb3edad8b7b675431ca8fd137e96e86cb1cbed18aa694f` |
| `installed-matched-handoff/selected/checks.sha256` | `5c048e3e108b4598cabb72af37379cf640358129c1531dbc5e7c4e93d21108c0` |
| `physical-boot-inputs/checks.sha256` | `0f20e8104732f6f809af6f9a28c850f0b0533ef718b0748d0243497bb1c46374` |

#### Same-host quorum cuts on `f2dbb3d08`

The first clustered attempt stopped before starting any VM: the launcher
saw 4,942,444 KiB available against its 5,000,000 KiB guard. The retry
ran the installed package with the same guard, after retiring an unused
reproducible source checkout and without removing its signed bundle.

- Host FUSE passed the warm reply cut and minority checks. The guest
  virtiofs and vhost-user-blk checks covered reply loss and receipt retry
  or leadership change; the guest block minority case also passed.
- Native block passed mounted handoff, direct minority read and write,
  holder death, recall and lost-reply recovery. Native VFS passed staged
  edits, directory cursor continuity, owner loss, minority refusal, and
  recall with drain, retained state or an injected fault.
- With virtiofs and three voter VMs, the same guest recovered a held inode
  after minority `EIO` and handed the exact overwrite, resize and rename
  back to FUSE. Retried guest `fsync` neither committed nor published the
  edit again. The `nodev` alias negative case ran separately.
- Standalone clustered ublk recovered all 1,024 blocks after restarting all
  three voter VMs. The minority writer got `EIO` on direct read and write,
  retired, and the restarted majority kept the old grant.

All VMs ran under one QA host. This exercises the deployed carriers and
quorum or owner loss, not three independent power and storage domains.
The [standalone mirror control](../sustained-mirror-zvol/README.md#repeat-the-installed-mirror-gate-on-f2dbb3d08)
recovered exact data but did not pass the performance gate.

| Guest artifact | SHA-256 |
| --- | --- |
| Cluster preflight refusal | `6eb12c2335df3948b9023b4ab1e908483c5b2ef22786b5ee9f6394eb2178ce2d` |
| Ordered follow-up plan | `c337f65b4c6e78da4ec6f851152eeddb3ce1461f234d2c7867fb52c1d103d859` |
| Userspace cluster `results.sha256` | `b5b55b98228055e16f4cf09ed8f062e9fe87746e37368a17bd684c147127eefb` |
| Native cluster `results.sha256` | `f7dec80f3d74f11ae65a2540b4f7ac444055fab6195e679691ab237385becc94` |
| Nested virtiofs voter VMs `checks.sha256` | `240987ec8e2e742f203f95c9768ff7a91c633e6bc5a9c049993e5ae94cb1f8cf` |
| Standalone clustered ublk `checks.sha256` | `73f4f54c3c73f8f34f90fb053a0e30ec9b333c382d7327981aeaf90c8e9768a1` |

#### Software-RDMA source split on `f2dbb3d08`

Using the same installed CLI and Linux 7.3.8, the RXE run cut all three
voter kernels and held the source-to-Raft split across restart until
warm contact in one run and until the cold attempt in the other. In
both runs the same direct ublk reader refused warm and cold reads in
minority, then recovered exact data and drained before grant handoff.
The successor wrote and read three exact blocks. The switch trace
recorded the dropped traffic in each window, alongside the cold
outcome; no retry was substituted for the first cold attempt.

This runs the frame transport through software RDMA inside the QA
host. It does not qualify a physical RNIC, physical power cuts, or
independent failure domains. The verified RXE `checks.sha256` has
SHA-256 `5ec6166cd3506008a6b8278e1a6a414fa4ad297dfa825176940e81173d87da54`;
`rxe-kit.sha256` has
`69a592f452388eed8e64ad2f71173b8018b40e40539ac07bf5b6ff96098c43ce`.

<a id="offline-verified-c18ab8f1f"></a>

### Offline-verified `c18ab8f1f`

On December 17, 2026 UTC, the producer built revision
`c18ab8f1f496c9b8681c828c374ef47c6e44bebd`, tree
`16457d2b9f4de357132efe6f64e6f36548010ed2`, without source overlays.
The disconnected receiver verified the QA signature against that exact
revision and imported 42 paths into a fresh Nix store. It checked the
installed Linux 7.3.8 modules and reconstructed the workspace export
byte for byte. Unsigned and wrong-revision bundles were refused before
import. The signed bundle independently carries the workspace closure;
the redundant producer workspace export was retired after the comparison.
The installed CLI SHA-256 was
`0bbe7b59a309c482fd3d6a2852db35732dade014aee425701ba47e3a00a6cc78`.

This revision includes newer Pool publication checks. Do not assign the
previous revision's carrier or recovery evidence to this package. The
ordered recovery, correspondence and local carrier reruns are staged;
this record covers production and installation only. QA signing is not
release signing, and the receiver is not a second operator's rebuild.

| Guest artifact | SHA-256 |
| --- | --- |
| `producer-plan.sha256` | `95954aafed688c7c686c0dc044136524de7d7d8e4d74b91bbaf897169ee4bf63` |
| `bundle.sha256` | `05fb09f6a76249478dada1126bd15315d25bf1a08df2da503bf96122806ec909` |
| `checks.sha256` (offline install) | `9fec322801835b1ca0681a5039498b81cc12f9c886877a7d4d646c3940092629` |
| Workspace export reconstructed by receiver | `beb14ed7d020cb2047e6cf1746f603af20013632c1870e9facd06d7962ea485a` |
| `local-stage-plan.sha256` | `f524b2ed4854f92e17646104e999a17ee02fd897fa31dea9be3af09431db5e9e` |
| `carrier-stage-plan.sha256` | `1118fd343632f0c99202a2fe9591a53a6d87fe39d17aa56df62933f090497729` |

#### M2 guest recovery on `c18ab8f1f`

The exact offline install passed the raw loop capacity sweep, grant cuts
on both sides of selection, canonical selector cut, and a second cut in
each of the two repair slots. The external-boot fixture passed all four
phases on emulated NVMe, including device and UUID refusals before writes
and the corruption and recovery checks. The pinned proof and circuit run
passed on this source and installed package. The native and mounted carrier
runs have their own results; this section does not claim them.

The emulated-NVMe initramfs is retained with the packaged kernel digest
for the [approved physical procedure](../power-cut/PHYSICAL.md). Its
extracted `tidefsctl` is byte-identical to the installed CLI, and its
`init` and BusyBox match the recorded inputs. No physical cut was run.

| Guest artifact | SHA-256 |
| --- | --- |
| Raw loop capacity | `ee65b582626105a51d305e796719025ce0e00cc7ad520a4ebde3d9f65f9eb49b` |
| Grant cut after selector | `4d097d2ab025e41d7a0cfebfd93034858fe2035f54c19ce5481c07bb166066ec` |
| Grant cut before selector | `fd61eb618c3687ff8dc9d8936e490c0c4f29c8ff36e211eb93839a96c228028d` |
| Canonical selector cut | `97ce03916d71438299d0913f6f95e368c6c5c0184061718853d78e322734eda6` |
| Second cut, repair of slot 1 | `4b8d77ab229dcc305299dd7944a361c35dbab8ec2ff86d1876e9a4ba8f7c0a8d` |
| Second cut, repair of slot 0 | `c38105cb7a76b2de7991dc1f3cfa1dbb4518b996c47ba6488d6bb23b775a2780` |
| Emulated NVMe run | `47754b40e9bc795c2abf2ecfedb6972c7fdd1403509d82791970dd269cb2335d` |
| Proof and circuit correspondence | `0b36b0f1f19aa1f564a680a42b099dc5202a5f960e6f68ca115e12095e02267f` |
| Physical procedure boot-input checks | `38cb95b26d1e1a4e9f30a7c0e7bf36170c022404647dfeaec4d839389214b844` |
| Rehearsed `boot.cpio.gz` | `e2e09d37715a4c0487f399d282d42eff73a67faff5cbac37b07ddb8086a72cd3` |

#### M3 and M4 guest carriers on `c18ab8f1f`

The disconnected install passed the local owner-loss, native block and
native VFS runs with its packaged Linux 7.3.8 kernel, and the mounted
mirror rebuild and device-lifecycle tests. The seven M4 rows passed on
the installed authority: named, named-reset and pinned-reset virtiofs;
named, in-flight, failed-barrier and failed-selector guest block.

The first M4 attempt stopped before boot because the staged runner's
evidence directory was missing. The first log was retained. The retry
created that directory, used the unchanged pinned inputs, and ran all
seven rows. The mounted FUSE handoff separately completed exact reads
and a fresh open while the fallback-root hold was active. At the
selector hold reads stayed blocked, and the rearm test observed an
entry completing before the next release.

| Guest artifact | SHA-256 |
| --- | --- |
| Native owner-loss, block and VFS | `89ba95ca59f2fb5547d970228101e745a6ce887ad62c3937dbda39f960e87c8f` |
| Mounted mirror rebuild | `3855510b1ef1bf79f151986af81537061f32d7eec9029500a246edb5dcc301d9` |
| Device lifecycle | `5e37c294948df4c2b72d48eaf0ec95d057f88fa16dd2b9a5e515008aea69e226` |
| M4 preboot refusal | `66a159e4fe3eaa0cc9ee45e711b1cbed2e5942f1fe8381e6f4c4bdc069ff7df5` |
| M4 retry carrier plan | `b6a927b8f654224e8a82513b4fe05e490cd4adb1a96d0e35a64d44d4577a19ce` |
| M4 seven-row result | `dd0b851fd43c7b1e6bcb16ac1239be89c89c351811fce4027e13e9d9ed1c0195` |
| Mounted FUSE handoff | `8c2717323a351b022e5bab02d24cae60753e08a467ab889842924705b57170e4` |

These runs do not establish physical persistence or an equal-guarantee
performance pass. The clustered and physical gates have separate evidence.

#### M5 clustered guests on `c18ab8f1f`

The exact offline install passed the userspace and native grouped TCP
cases, the standalone nested virtiofs test, and the standalone clustered
ublk test. The userspace tests cut or recalled owners with requests in
flight, then checked retry and durable publisher identity. The native
runs covered minority refusal, recall and handoff, lost replies, and a
retained directory cursor. The nested virtiofs guest kept its mount
across minority EIO; the successor recovered the exact files and retry
did not add another publication. In the ublk run, all three voters
restarted, all 1,024 blocks matched on cold open, minority direct reads
and writes refused, and the successor kept the authorized grant.

| Guest artifact | SHA-256 |
| --- | --- |
| Userspace clustered groups | `e52a291cfd3c54f66c07cba827be222c84c1fc92089222bdb1e17bf0a259d986` |
| Native clustered groups | `7eb750e22a4900711e1442e09ebc54a6b9ddb518bf546046ea788718b94e3eed` |
| Nested virtiofs voter VMs | `5ed64f5063bd59f377f9c518a76776eea277f074efddc8c3af501e6ec8ae5ae7` |
| Standalone clustered ublk | `0266b588662403db8a31eff65df559f45a18e6be218556f6db121d74e5ba9184` |

These were separate guest kernels on one QA host, not independent
compute, power and data domains. The earlier software-RDMA and
sustained OpenZFS runs apply only to their own installed revisions.

#### Simulated PCIe provisioning on `c18ab8f1f`

The disconnected install's binaries and Linux 7.3.8 kernel ran the
[Linux provisioning check](../../gateware/frame/linux/check.sh) using
QEMU's PCI proxy and the simulated card. Both virtio functions passed
PCI configuration preflight. Linux wrote both snapshot sources and the
card served exact reads after the original owner was lost. The check
also passed shared DDR arbitration and reuse after function reset,
independent MAC drain, clean handbacks and unresolved retirement after
a lost reply.

The first invocation stopped before boot because the private
`/run/tidefs` parent was not traversable by the unprivileged runner.
The retry changed only the private staging directory permissions and
checked access under the runner identity. It used the same installed
binaries, source and dependencies.

| Guest artifact | SHA-256 |
| --- | --- |
| First preflight refusal | `7fd215fcb7a49a69d79aac3bf724f4d2f69eb70fd6deb1f7abfda33034c49f6b` |
| Retry plan | `cf8ead107406900963b5388199fa047c014c66c6157b16f1006f561aea795630` |
| Provisioning checks | `a16db595b8126a2ed480f3e0f3e54bb7cdc85ee86f06c0cf8d36969033f75aa1` |

This is not M6 acceptance. It does not exercise a physical PCIe
endpoint, on-board timing or resources, electrical links, physical
DDR, or DMA and reset isolation on a real FPGA.

### Offline-verified `aaf6e1b43`

The first exact offline package after the direct replacement accounting
and mounted mirror retirement changes used revision
`aaf6e1b433a1950b506bb945add4eca4010e7a5e` and source tree
`958bfd2e4cf1a845024976e0187c6e988aae807f`. Both builds used that tree
without source overlays. The disconnected receiver started with an
empty Nix store, refused an unsigned bundle and then the wrong selected
revision without importing either, verified the QA signature, and
installed all 42 paths. Both native modules matched the Linux 7.3.8
kernel release. The receiver reconstructed the workspace export byte for
byte before the redundant producer export was removed.

| Guest artifact | SHA-256 |
| --- | --- |
| Producer plan | `88660cf38a19e6d5bd596b53e432b46a64d6f8448d083a370f17d9e89640251a` |
| Signed bundle checks | `3750d08f3d3e9d2cee5525e640695e32ba2dc3abb4c2941b9e3e4a8abcc17ba6` |
| Disconnected install checks | `9b571dc98f2f473dc1677bce256ebb0e51aa563acaa4aa4b60a8d8fdc5961062` |
| Reconstructed workspace export | `899f86fd2081cdf5bfb3449495d8412e96e68828c0294ab143e0df3b59048253` |
| Installed `tidefsctl` | `10551ce8d56716f1900358b6b5003dbd149265f4c2dfc27fc9e247e33ee478c9` |
| Installed `bzImage` | `d6f231090263764d820d4564fadf773760132d3809f1b9f2fdd667b99329a38d` |

This is a QA install, not selection of a release revision. The results
from `c18ab8f1f` do not transfer to this package.

#### M2 guest recovery on `aaf6e1b43`

This install passed the raw loop capacity sweep, grant cuts before and
after selection, the canonical selector cut, and a second cut in each
repair slot. The external-boot fixture refused the wrong UUID and missing
device, then verified the acknowledged rename and FLUSH after two QEMU
cuts. The corrupt-frame boot returned `EIO` through both FUSE and ublk
and confirmed fresh admission refusal. The host backing stayed powered.

The pinned correspondence run checked the selected root publication,
frame and receipt models, the software Join, and the extracted Kôika and
clocked RTL fixtures. This is correspondence evidence for the checked
paths, not proof of the complete mounted implementation or physical
FPGA acceptance.

The original NVMe rehearsal's initramfs is retained as historical
emulator evidence only. Do not boot it on the physical bench: the
[namespace-guarded fixture](../power-cut/PHYSICAL.md#namespace-guard-rehearsal)
replaces it and checks the intended NVMe namespace before mounting. Both
initramfs versions used the exact installed `tidefsctl`. No physical cut ran.

| Guest artifact | SHA-256 |
| --- | --- |
| Ordered recovery plan | `188521d5ca481e1f0bf8d94c59e270eee54468c06e52dc8810967fc486214003` |
| Raw loop capacity | `468152c428cdefe947c7a5d030e635716aa7659537de3ce0f9c0cbfad5b6fcca` |
| Grant cut after selector | `84349b5370b428b4066475182079d719291427a43bd96ba8efc773d27300c923` |
| Grant cut before selector | `b704cf51182638b74e06ee2770be211399a9575b9b6cf6634d370c8e40cfaf16` |
| Canonical selector cut | `73ce8106ba686d59855f571dd8ee70a809fad929ea024bd00df650f76159f653` |
| Second cut, repair of slot 1 | `80bf7faf32e5b0bb91a31c01d3811db80efff8e359e9d08c545e0370a41af3fc` |
| Second cut, repair of slot 0 | `d2f383efc5f76ab210e766dbe78614582ec54138e0367b6d4f27f858767305b6` |
| Emulated NVMe run | `d6d2c49bb678bd46a45708d7309be81c40ac82ef019211864278ed1404977c80` |
| Staged initramfs | `b62f76724df240b6aa9582b8fcf60e943f305e55f543d160517fe07fa90133ab` |
| Staged boot inputs manifest | `ca25e227a36368288b2a9941c218c8b3d490d2b888ee7337387a2b0752060ad1` |
| Proof and circuit correspondence | `187d356da3ddc74ddff705b55938bb7debaa67bde2cfd1631993d1889da71e61` |

#### M3 and M4 guest carriers on `aaf6e1b43`

The packaged Linux 7.3.8 kernel ran the host and guest carrier checks.
Pending FUSE and ublk operations failed when their owner died; a new
owner recovered the acknowledged state. Native block refused a live
owner and recovered all 2,048 blocks through ublk after the acknowledged
native FLUSH and the VM cut. The ordinary native VFS suite passed all
513 boots. The mounted mirror fixture rebuilt a missing member from its
survivor, checked the retained snapshot, and wrote through a successor.
The device lifecycle and all seven local virtiofs and vhost-user-blk
cases passed, including reset, failed barrier, and failed selector.

The FUSE handoff completed 125 paced exact reads and a fresh open while
holding a fallback root. The selector hold blocked both paths, and an
entry completed before the next release in the rearm test. These checks
are not a sustained performance pass, a near-full refill pass, or
physical power-loss evidence.

| Guest artifact | SHA-256 |
| --- | --- |
| Native owner-loss, block and VFS | `0dae7c88cd4b3b4bad5995e0689bbe23c6618ed8a0ae7f4b218f6081a9c3518c` |
| Mounted mirror rebuild | `36635164974625df3d87e325bcaf3d188a38cfbc85b910294ae52106e0ca0309` |
| Local carrier plan | `1b0e8bab174763ec73755708098c916d93fb204a5e022d2a9dec6c3381b556f2` |
| Device lifecycle | `b801928df05bf7c53ba4427c18f566c50decbf6d657485b035a301651f383a97` |
| M4 seven-row result | `f11f56372cbd1135f7cfa72fe9225ee713c69db9ddfd851b6c13ce0dc8ed8027` |
| Mounted FUSE handoff | `fe9450fc4484e6293c9dea49a51c03494c6bfe6aa4a4defe893448038522a09f` |

#### Sustained performance on `aaf6e1b43`

The [installed ublk comparison](../sustained-mirror-zvol/README.md#repeat-the-installed-mirror-gate-on-aaf6e1b43)
passed cold byte verification in every arm but missed the sustained
write target. The OpenZFS reference also exceeded the stability limit.

#### M5 clustered guests on `aaf6e1b43`

The packaged CLI and Linux 7.3.8 passed the userspace and native grouped
quorum runs and the nested virtiofs voter-VM run. Standalone clustered
ublk recovered all 1,024 blocks after restarting all three voters and
refused the direct minority write while retaining the old grant. Its first
attempt stopped on the memory guard after installation but before boot;
the retry staged only the consumed source paths and kept the same memory
guard, runtime hashes and fixture hashes. These were isolated guest
runs, not three independent power and storage failure domains.

| Guest artifact | SHA-256 |
| --- | --- |
| Grouped userspace quorum | `2050f0298a207b30442128a358e05da05aa52043e478c0c64177d5715993cc06` |
| Grouped native quorum | `94f0b86882c3d17c4a662f050e4ccfa33d97790aaaa01f3a95cd33cb33fbe44a` |
| Nested virtiofs voter VMs | `7714000341c876092c2b78a851675c533918132dea191f933832e56d161008b4` |
| Standalone clustered ublk, verified final manifest | `c091d05270d3c9227f09074ac4d3b410532ae0402ec651eeb88209abe96ec93a` |

#### Supplemental local-root and receiver checks on `aaf6e1b43`

Rocq 9.3.0 with Stdlib 9.2.0 compiled and checked the four exact
local-root model files changed since `c18ab8f1f`: cached whole-file reads,
ledger publication, reclaim runway, and retained snapshot scrub. Their
277 explicit assumption checks reported closed terms. The unchanged
`PublicationBudget` dependency also reported all 22 checks closed. These
are model checks, not a proof of runtime correspondence for these paths.

In an isolated receiver, unsigned, wrong-key, wrong-revision and altered
archive, roots or closure inputs refused before Nix import. Valid QA
signatures did not let altered closure contents or swapped module roles
produce an installed profile. The untouched bundle then installed all
42 paths in a separate empty store and reproduced the expected runtime
hashes. This uses QA trust, not the approved release signer or an
independent rebuild.

| Guest artifact | SHA-256 |
| --- | --- |
| Supplemental local-root proof checks | `99f5d0b4b73f85efb77c02e5b92dcd2b6d7b963d21e3ce0a0fb9d1b2ed69b6ca` |
| Offline receiver refusals and positive control | `76e01cab862ec77b2062ac2bdd98040d21847578a9518dfc221de28d52127a34` |

#### Software RDMA and simulated PCIe on `aaf6e1b43`

Both RXE source-split cases passed, holding the split until the warm
and cold checks respectively. The same ublk reader refused direct reads
in minority, recovered on quorum, then drained before handoff. The
successor read the exact two blocks, wrote the third, and read all three.
These are software RDMA results, not physical RNIC or independent-node
fencing evidence.

The packaged Linux provisioning and launch path passed on the QEMU
PCIe proxy and Verilated endpoint, including both virtio functions,
clean grant returns and unresolved retirement after a lost reply. The
simulator does not qualify board enumeration, DMA or FLR in the physical
shell, clock timing, or a mixed software/card cluster.

| Guest artifact | SHA-256 |
| --- | --- |
| Software RXE, both source-split cases | `c4a92e6f6791e372a655defda4e42fc76277a69330d92b38b36bea7d874f45ca` |
| Linux simulated PCIe provisioning | `ae80ceb6f8fba946ddf00181f6cd750ff5a56491cd116a21a1eca829d2521c4b` |

#### Same-guest clean rebuild of `aaf6e1b43`

The QA guest rebuilt the locked workspace, Linux 7.3.8 kernel and both
native modules from the exact selected tree. The four package outputs
were absent from the private build store before compilation. The build
used pinned dependencies and the verified Cargo vendor input, with no
network or substitutes during compilation. No previously built product
outputs were imported. All 42 store paths matched the signed closure's
NAR hashes, sizes and references. The CLI and kernel file hashes matched
the installed copies, and both module hashes are in the rebuild record.

This checks producer reproducibility on the same QA guest. It is not
a second operator's rebuild, an approved release signature, or a new
release candidate.

| Guest artifact | SHA-256 |
| --- | --- |
| Clean rebuild plan | `748ee3b0d40089273aeb7a5fdccf90025eca23450be5e099442e298ed8c35ada` |
| Verified rebuild and signed-closure comparison | `2bf342e96bf4107d67a5ccb542a1ad293249f2a0d1ac2679a57c3a773784479c` |

### Offline-verified `ba575dbdb`

The December 17, 2026 QA package used source revision
`ba575dbdb294c50aab15afb1e2ee241e120aab2d` and tree
`63125c02636544bcb302d1d456158fed0cd2d310`. Both builds used that tree,
without product overlays or network access during compilation. An empty,
network-isolated receiver refused the unsigned bundle and a request for a
different revision before importing any store paths. It then verified the
QA signature and installed the exact closure: 42 paths and 409,776,288 NAR
bytes. Both native modules matched the Linux 7.3.8 kernel release. The
receiver reproduced the workspace export byte for byte before the redundant
producer export was retired. The first package attempt stopped before
import because the runner had not created its evidence directory. The
retry used the same verified build outputs.

| Guest artifact | SHA-256 |
| --- | --- |
| Exact-source build plan | `ab7c4f326bbd6c82d522d47e6127263382a38024c07af31146982ed05c0e1614` |
| Package retry plan | `d807574447dafde00884ae55e9439b0a7ad5358c490006847705fc7ff64b7fe8` |
| Signed bundle checks | `caaaa0afecc0d38fbce649191f607b845d4964f5b058b6151d3f274b4a4e57b9` |
| Disconnected install checks | `7087b3a800d91729bced1f6baba08da868e8dd80ccc716b79772fd0a49ae0ff4` |
| Reconstructed workspace export | `3039d3ab163fbf758f1cfcb61047845ba041d39b32e1617f763ccb09fd4d2830` |
| Installed `tidefsctl` | `1cd09e11481aad475a75b04e0b15866c60c35bcb3e9ead0ca9a780d03dee8e48` |
| Installed `bzImage` | `d6f231090263764d820d4564fadf773760132d3809f1b9f2fdd667b99329a38d` |

The installed loop-member mirror sweep also exposed a limit of a fixture
that predicts refusal from nominal member size. At 17,936 KiB, the first
history had 221,184 bytes available before degradation: the rebuilt pair
scrubbed successfully and recovered the first synced write, live bytes and
retained snapshot on cold reopen. The old refusal assertion then stopped
the sweep. A fresh history at that size, with 217,088 bytes available,
refused safely and recovered exact survivor data. Six more histories at
217,088 bytes, three per missing-member position, also refused and
recovered correctly. The rerun kept required refusal with pending binding at
17,920–17,928 KiB and required a writable successor at 17,952, 17,984 and
18,048 KiB, in both positions. Both intact controls passed. The checked
rerun record is
`9e3f8b75ae67a60dec8e8ef976671b0dd34c5fe3344ea1dee6eb55c0e0fadd48`.
This does not establish a stable capacity threshold, qualify the concurrent
mounted refill workload, or replace physical recovery tests.

This is a QA install, not a release freeze or an independent rebuild.
Guest, physical, and performance results from other revisions do not
qualify this package; these results in turn do not qualify later code on
`master`.

#### M2 guest recovery on `ba575dbdb`

Using the signed QA install above, the grant-cut cases recovered the
original member roster and replacement binding before and after the
first selector was durable. The canonical selector cut and the second cut
in each repair slot also passed. The NVMe rehearsal accepted only the
intended scratch namespace; the wrong ext4 UUID, wrong device and missing,
zero or mismatched namespace identities were refused. After QEMU was
killed at the observed acknowledgement and tear markers, cold recovery
returned the acknowledged rename and volume bytes. Selected corruption
returned `EIO` through FUSE and ublk and was refused on fresh writable
admission. The host backing remained powered throughout.

The pinned correspondence run checked the selected root, frame and receipt
models, software Join, extracted Kôika, and clocked fixtures. It passed
186 frame-check cases across 3,424 sampled beats, 29 LiteDRAM transactions
and the scheduled replay against file-backed receipts. This is checked
correspondence for those paths, not proof of the complete mounted product
or a physical FPGA test.

| Guest artifact | SHA-256 |
| --- | --- |
| Grant cut after selector | `fd6dacec8b0c04ec3e017b4a1caa4860e0c5cc26d475814150ef68b8e97b462e` |
| Grant cut before selector | `8db27ea0ee01f68471b4e2d70fc437cad7d19e4b736a144261106797b30ead1e` |
| Canonical selector cut | `f1c4b267fcd43d1d88a8b00eca68721f763a88250fa42c0df38c5a33c26b4098` |
| Second cut, repair of slot 1 | `a03b0002a5d3df695f20645102ab706cabca70b609053763af24df25d2414b3a` |
| Second cut, repair of slot 0 | `4ad4034253413cd88fcdafed2df3be27a31cb879a69b780e8dc3c5205e0249ec` |
| Emulated NVMe run | `5a891115388b577446de708f624b5067903ab5fd364104ce5d45325c7f00b833` |
| Proof and circuit correspondence | `909c8cdc840bdb90b8d9dbf49c099bc45194e6386a8d5c3bc043a55106fdd280` |

#### M3 guest host paths on `ba575dbdb`

Killing the ordinary userspace owner with pending operations returned
`ECONNABORTED` through FUSE and `EIO` through ublk. Fresh attachments read back
the acknowledged state. Native block refused admission while the
userspace writer still owned the volume. After export, a native FLUSH
returned success, the host killed QEMU, and fresh ublk read back all
2,048 blocks exactly. The ordinary native VFS matrix completed all 513
boots on the packaged kernel. The four mounted mirror histories verified
missing-member rebuild, the retained snapshot, and exact readback on a
fresh writable successor, including cuts before and after the selecting
write.

| Guest artifact | SHA-256 |
| --- | --- |
| Owner loss, native block handback, and native VFS | `3faa8e1bce1023598bcbf6b555d11d386803129854ae1273f0b8caf1fc27976a` |
| Mounted missing-member rebuild | `e7f46a891d8fcacf0dd774605bacb7218ab5943e593abc64fc158be00f0d6888` |

These are guest recovery results. They do not establish physical
durability, nor do the four mirror histories replace the concurrent
near-full refill test.

#### Local guest carriers and proof delta on `ba575dbdb`

The installed CLI exercised overlapping-media refusal and recovery on
Linux loop devices. The three virtiofs rows and four vhost-user-blk
rows passed, including reset, handback, and failed barrier and selector
histories. The installed FUSE handoff separately checked that exact
reads can complete during receipt, replay, and root work, but wait while
selection is held. The re-armed control admitted one selector before
the next release.

Rocq 9.3.0 checked all seven changed local-root models against their
exact Git blobs. All 67 reported assumptions were closed; the unchanged
`PublicationBudget` dependency also closed all 22. `rocq check` accepted
the compiled units. These checks cover the models, not refinement to
the complete binaries, and the carrier rows are local guest tests.

| Guest artifact | SHA-256 |
| --- | --- |
| Loop media lifecycle and overlap | `28ab39b5ca1c0e1b224c9ba0b086ec8e374f247753223b34fa7a58321eb9367f` |
| Local virtiofs and vhost-user-blk | `b5adf665c260d6d4333ae32bb43658d924d857d7b059f2e8b6255394b5076e5c` |
| Installed FUSE handoff | `409aaf67b867619fe16dbd37b2e7603c92cdca025e5fd86f3f344480591516ee` |
| Changed local-root proof units | `14541092887291e6a08efefd7ee42f135cf51b498d86d411082278950751470b` |

#### Clustered guest paths and receiver controls on `ba575dbdb`

Using the same QA package, the clustered FUSE, native VFS, native block,
virtiofs and guest-block histories passed on the guest lab. The distinct
virtiofs voter guests recovered the synced edit after retry without an
extra commit or publication. Standalone clustered ublk recovered all
1,024 blocks after all three voter guests restarted. A direct minority
write was refused, and the returning majority still held the original
grant. The voters shared one physical host; this is not independently
fenced, multi-host acceptance.

The disconnected receiver refused unsigned, wrong-key, wrong-revision,
changed transfer, changed output roots and changed closure before import.
It refused a QA-signed closure mismatch and QA-signed swapped modules
before exposing a profile. The clean control installed the same 42-path
bundle in a separate empty store.

| Guest artifact | SHA-256 |
| --- | --- |
| Clustered userspace paths | `161dab98d061a7a8f873f54cc79deecb37428e94f3f52ff3e32178989ebfc1c4` |
| Clustered native paths | `8485c0baaa687ac35aa3403305598a8227964d4d809ef877bff30cc953a12c90` |
| Virtiofs with separate voter guests | `6a2479dbb118647bbc4da208f83f03879316350fb3f9cf8d0d3b371cde487552` |
| Standalone clustered ublk | `85d84a4121243808076c9c80bbb29c49d44f1905a9b699782da3140b4bf12ad6` |
| Disconnected receiver controls | `176faffed0ce9b990553bde1682c8f5bd324ef8d9c59aca63012eb4e910237d1` |

### Offline-verified `fbded6dfa`

The QA bundle pins revision `fbded6dfa393787dd268101e0c252ef658f4fcef`
and tree `496a4fb922d800318b67bf731446aec710de7ebb`. It contains the
landed reserved-file carry and grant-batch fix; its source includes the
12 MiB mounted recovery fixture. The empty disconnected receiver
refused the unsigned bundle and a signed bundle for an unselected
revision, then installed all 42 paths (410,243,568 NAR bytes). Both
native modules report Linux 7.3.8. The kernel and native module outputs
match the preceding bundle byte for byte; the workspace was built from
this revision.

The changed `CoupledFilesystemFallback`, `FileGrantBatch` and
`ParityByteRanges` models passed Rocq 9.3.0 with six checked assumption
reports closed. This checks the models, not refinement by the Rust code.
Using the installed package, the emulated NVMe test refused the wrong
scratch identities, cut the whole VM at the durable-write and torn
publication markers, recovered the selected bytes and denied access to
selected corruption. The retained initramfs is from that run. It is not
a physical power-cut result or a substitute for the mounted refill gate.

From the same source revision and locked vendor closure, the separate
frame and receipt check verified disk rotation and acknowledgement-floor
models, matched nine checked producer/receipt/Join theorems to their
Rust source blocks, and replayed the scheduled Kôika circuit against
file-backed receipts. The RTL runs passed 186 frame cases with 3,424
sampled beats and 29 LiteDRAM transactions. These are correspondence
checks in software and simulation, not physical board results.

| Artifact | SHA-256 |
| --- | --- |
| Signed manifest | `514038277b4730d08fed3ad3ff2a926cbfd0a17f573da2e80c43d8ebd0838d91` |
| Compressed transfer | `d6b73ad4367c55b3becdc062a32449d1aa833c59c7c88d3d832ce4e1273161eb` |
| Bundle hash list | `d52bb095d022da4bbc8e09d0de081f0fa8a4d571f1ae40662a5d24f387a2a65d` |
| Installed `tidefsctl` | `616d05d98c78e6b42810b2e7fe11d9f4c736ded8affc5fd308f32255b760a835` |
| Disconnected install log | `9d0b7d8246dd18adc77dfb0f1b73afd805bee01b608ea856cfcff32725b844c4` |
| Changed-proof check list | `daa52697ffd558809614e75f5cbc0b294c35c20c15c9c58515606afdadf1363a` |
| Emulated NVMe recovery check list | `b8c7a1df247b2abe787c1913884a434c13aa1f9eadc9e9ee732ed3621315aa81` |
| Rehearsed initramfs | `3b013d80aa05f6c84aa4a74c4e23617ec9c5cad27493834662dec1cc6f1d16df` |
| Frame, receipt and publication check list | `7f0d03c6f6f56f564e2b3b71a88fa894d1362199f75d2ecf9afd9a98754a4538` |


### Offline-verified `b58efe838`

The QA bundle pins revision `b58efe838a889f2f5aaa95ec0a0bf3ad5504f4de`
and tree `511ad5822fd3d0206776721c283ed495fef497a2`. The workspace,
Linux 7.3.8 and both native modules were built from one clean source
revision without overlays. The disconnected receiver started with an
empty Nix store, refused unsigned and signed-but-unselected bundles,
then installed exactly 42 paths (410,623,976 NAR bytes).

A separate empty, disconnected QA store installed that same signed bundle
and ran the checked-in [`--overwrite-faults-only` fixture](../ordinary-native-vfs/README.md#repair-a-witnessed-overwrite).
Across 46 QEMU boots, native VFS and host FUSE returned the exact
predecessor or replacement bytes required by the selected state. Native
repair retried after injected stop and witness write failures; the
fixture checked what could change on disk and refusal of selected damage.
The row does not cover writable recovery after loss of the witness or a
torn continuation before a successor witness becomes durable.

The same package also passed the [emulated NVMe rehearsal](../power-cut/PHYSICAL.md):
wrong scratch identities were refused, the whole VM was cut after the
acknowledged FUSE rename and ublk flush and again after persisting the
injected tears. Cold recovery verified the promised bytes; deliberate
selected corruption produced explicit read errors and refusal. These are
same-guest QA installs and VM faults, not real power interruption, an
independent release rebuild, or an approved release signature.

| Artifact | SHA-256 |
| --- | --- |
| Signed manifest | `073a9a0b01347de5f1fb7067a61d4f3acc96bd479008c1c686f22296515a329b` |
| Compressed transfer (146,127,262 bytes) | `48c696dfa7d1397f5f05b07d8fbf1821f3e6f37cb17f589447a578f308265b62` |
| Bundle hash list | `f5cf1c8b86d616c26105084253df2e8cd603bd4cefd84f8bd8a8585b74fd1519` |
| Disconnected receiver check list | `19d8931450341a0eef4203b34520c9fd93a026d79753d4e353daebb33d0a35b3` |
| Mounted overwrite check list | `0c671f4a27bd574cd956f67adf7d914b6f4aa4aae4e0c285197e6a2817d8a4c5` |
| Emulated NVMe recovery check list | `0cdd553c8ec30299e0ca388480641e5c42bb36f88d6536c149107b979778658f` |

### Offline-verified `80fd3c4db`

This QA bundle pins revision `80fd3c4db17763b1c0a807c7776112b265c013ce`
and tree `b6e083d0c05cf42b192ef08c3ca43cd0642ce018`. The locked native
outputs and workspace come from that clean source, with no overlays.
The empty disconnected Nix receiver refused an unsigned bundle and a
signed bundle for a different revision, then installed 42 paths
(410,707,000 NAR bytes).

A separate empty store installed the same bundle and ran the checked-in
[overwrite recovery fixture](../ordinary-native-vfs/README.md#repair-a-witnessed-overwrite)
using the installed `tidefsctl`, Linux 7.3.8 and native modules. All 58
boots passed. A whole-member comparison confirmed that a writable mount
with an exact durable stop changed only the witness, before a new file
write. Pool custody alone did not write. An injected write failure left
the member unchanged, and retry acknowledged a replacement read back by
both native VFS and FUSE. Damage to selected records and an ambiguous
suffix still caused refusal. These are same-guest QA results with a QA
key and VM faults; they do not establish independent release provenance,
physical recovery, or the pre-witness continuation fix.

| Artifact | SHA-256 |
| --- | --- |
| Signed manifest | `baf0fc45fcd41ae202901cf7ca8c13f54c7371d43129e89d4d1e2c15ad4c9124` |
| Compressed transfer (146,553,062 bytes) | `36ec1e2ced4dd0090612fd0eae08d772d5c5191fb47a5e226e6455d187d8bd81` |
| Bundle hash list | `5800467c7f4d92dbec54d31508a3d674b8393e835225c496dba30e0bf12f3338` |
| Disconnected receiver check list | `82909a60fe7f25762b37dafbb77e4f650a19293c2397259de33c4e4970acd0cd` |
| Mounted overwrite check list | `da4cd297a9e47ea25c6d1d37f1952710394cf104f5097a315adab069adb5d965` |

### Offline-verified `67ddb6080`

The QA bundle pins revision `67ddb60809d2bd54260d58b541f529785d5add0c`
and tree `ff936f9b2034c9914e3191d42761554b709ffc43`. No source overlays
were used. The pinned native output paths and bytes matched the previous
QA build; the locked workspace was rebuilt for this revision. An empty,
disconnected Nix store refused the unsigned bundle and a correctly signed
bundle for a different revision, then verified and installed 42 paths
(410,721,288 NAR bytes), including Linux 7.3.8 and both matching modules.

Fresh disconnected installs of the same bundle passed these checks:

- **Reservation and overwrite recovery:** 17 `--refill-frontier-only` and
  62 `--overwrite-faults-only` boots. The selected reservation advanced
  from 12,297 to 16,400 without a successor receipt. FUSE preserved an
  intact reservation, refused torn records for writable import, and
  retried witnessed repair after injected failures at both writes.
- **Emulated NVMe:** wrong scratch identities were refused. The whole
  VM was cut after the acknowledged FUSE rename and ublk flush, then
  again after two recovery tears were persisted. Cold reopen returned
  the expected name and volume blocks. Selected file and volume
  corruption returned explicit I/O errors; writable attach was refused.
- **Host handoffs:** the FUSE/native VFS backup-descriptor cut reopened
  the exact selected bytes and hard link. The mixed native-block
  pending-growth cut reopened all 2,048 blocks through ublk, with the
  intended growth replayed.

This is one QA package and one physical development host, not independent
release signing, real NVMe power interruption, independent cluster fault
domains, approved performance, or physical FPGA acceptance. A torn suffix
without a matching successor witness still does not authorize writable
repair.

| Artifact | SHA-256 |
| --- | --- |
| Signed manifest | `d3e76b5d984a1c10c351419121d8147f4419beb5c958956f5ad5a39fdb27f035` |
| Compressed transfer (146,166,338 bytes) | `0b7161759cdc4629ae87aa43390a3f97fdfb409b8fab23ef62438e386a62b833` |
| Bundle hash list | `8e720205f8e801489d9abb2e96d6ae469d7b64eeb1c642e649c21c24a65dcee4` |
| Disconnected receiver check list | `7095908688f90f1d0003a2872240960b50cce0659060f07cf4818dd694f0f1f8` |
| Installed `tidefsctl` | `4759ac7346cf8ad9862bed2c0c4d3216d4b39e4fda73dea4c75fb33400d30c19` |
| Mounted reservation and overwrite check list | `eadee0b023dd2d12ab1757201ccd74ea591c026799c4e9cf39afbcfb05170ad3` |
| Emulated NVMe recovery check list | `302e6204fd74be3f15eefd164256892529069d70e49543f19b0754e526a7337f` |
| Rehearsed NVMe initramfs | `5d39fa88f37b736c8e1ed3ac2b949a3322ecc732144187efbc7a6a4212158b32` |
| Installed host handoff check list | `c20e382a8a91f519165823cc0c7e33d2fe14ef65d8415669ab84c0dd78aa0b1a` |

#### M2 correspondence on `67ddb6080`

The disconnected suite used the same locked source archive as the signed
QA bundle (`9acc00b28b2e7ed5cc79594d19ee9aec30631c66b95402a5693a4ca6f3fc8964`).
The root rotation and acknowledgement-floor proofs passed, and the Verus
checks rejected both injected guard errors. The frame, receipt and join
check matched the selected production blocks and checked nine closed
theorems. Extracted Kôika replay and clocked RTL passed, including 186
frame cases, 24 complete frame hashes, 29 LiteDRAM transactions, and
file-backed receipt join histories. These results cover the selected
proof and circuit boundary, not the physical NVMe or FPGA gates.

| Retained evidence | SHA-256 |
| --- | --- |
| Correspondence check list | `36fc2e7002101868f12597fdea67ac64e358421bdbc8dc4c3df3587923917e30` |
| Correspondence log | `64367167d7a25bbad1573a2705da97e3c817d16cefc9e7751ad7e66ec3c418bd` |
| QA-disk correspondence copy manifest | `ae94cd89fd2618a7aa3663c721ed0cbfd99774cad3d6381ee417b7edfb756ee8` |
| QA-disk recovery and software-carrier copy manifest | `6a4aa4dae936590a8fe6152dc4fd5e7e282a448a6634005c460a161d7050a67d` |

The QA disk retains the verified copies of these checks, including the
emulated NVMe recovery images. The separate QA transfer bundle was not
copied to that disk and is not a release-signed artifact.

#### Local guest reset and handback on `67ddb6080`

Fresh empty, disconnected stores installed the same signed QA bundle.
The mirror fixture checked exact survivor rebuild, the retained snapshot,
and a writable successor, including cuts before and after selector
publication. The packaged Linux kernel passed six device replacement and
rebuild cases and both loop-device lifecycle matrices.

All seven local mounted guest rows passed. Named virtiofs preserved the
synced file after VMM loss and refused a second owner during held reset.
The pinned-worker row drained both queues, reused scrubbed RAM for a new
writable guest, and checked both files through fresh virtiofs and host
FUSE. Named vhost-user-blk passed reset and ublk handback, including an
in-flight write. Failed barrier and selector writes returned `EIO` and
were followed by exact recovery. These are isolated software carrier
checks, not a physical power cut or a test of cluster fault domains or
late physical DMA.

| Artifact | SHA-256 |
| --- | --- |
| Mounted mirror rebuild check list | `38dbd86c8b86b3e5eda81b709d822716cd0db66d34e548ac0cd1d3f0b23eb8d2` |
| Device lifecycle check list | `594cc91dc2e89db913e5ed6561863c08b2677489cdb3c90a39c9cbf65747ba85` |
| Local seven-row guest check list | `0b64c51be1de33f57f3c670833b99fee2ca0d4ed95de74391066e7af66153b2e` |

#### Clustered native VFS on `67ddb6080`

A fresh empty disconnected store installed the same signed QA bundle.
In the mounted row, the first writer used native VFS. After rename and
sync returned, the fixture cut the leader VM, then restarted the whole
quorum from the original members. It verified the retained descriptor,
exact cold bytes, and committed grant return to a FUSE successor. In the
minority row, Linux refused warm positive and negative lookups, held-file
read and stat, and file and directory sync with only one voter. Both
rows found exactly one committed rename at index 3 on all three reopened
members. These were isolated VMs on one physical host, not independent
power or storage domains.

Clustered native mount and minority check list SHA-256:
`df5f22c5d924771b101c838ed72af6bce4ce1a0b2a0f7b321739c89aae872703`.

A second disconnected install passed the remaining six native VFS rows.
An edit reply released after controller loss and a staged rename
published after STOP did not produce successful old-mount observations.
Recall handed back to FUSE after the descriptor drained; a descriptor
retained past the deadline kept the old grant and excluded a replacement.
With a fault stalled in the directory output buffer, recall detached
before the fault completed and Linux refused without publishing stale
entries. The directory-cursor row also refused enumeration in the
minority and preserved the original cursor over a restart. In every row,
the three reopened voters contained one committed rename at index 3.
These checks cover the tested flat-root native carrier, not full clustered
POSIX or hardware fencing.

Clustered native owner-loss, STOP, recall and cursor check list SHA-256:
`1daa8f5674f062ee6be9a413cc21faabea85ecb352a38ae6fc7a776064a2eba2`.

#### Clustered native block on `67ddb6080`

A fresh empty disconnected store installed the same signed QA bundle.
After native block writes and committed grant return, the runner cut and
reopened all three voter VMs. The ublk successor verified both writes
and the hole, synced a third block, and returned its grant. A fresh
native holder verified the final state. The direct-only origin row also
verified refusals and exact split I/O across voter cuts.

The native holder returned `EIO` for both minority reads and minority
writes. After quorum returned, the read row allowed a committed grant
return; the unresolved write kept its grant and refused a replacement.
Killing the live controller left the consumer buffer unchanged on `EIO`
and also refused a replacement. Authenticating recall before releasing a
staged read prevented its completion and preserved the buffer before
committed return. The lost-reply election row and standalone ublk
restart are not part of this run. All voter VMs shared one physical host.

Clustered native block check list SHA-256:
`072532101100f92fa4e16ae906b31b0d4e24dd721fd4452b345420fbbef8e85e`.

#### Clustered host FUSE on `67ddb6080`

A fresh empty disconnected store installed the same signed QA bundle.
Both cases used the archived fixture without source changes and three
voter VMs with separate virtual block members on one host.

- **Lost reply on a used connection.** The fixture withheld the second
  durable overwrite reply on the same TCP connection and killed the
  leader before forwarding it to FUSE. The held file recovered the exact
  bytes. A new mounted FUSE holder verified them after cold reopen and
  grant handback. All three raw members agreed on exactly two committed
  edits, the last at index 4.
- **Interrupted follower replay across two edits.** The sixth overwrite
  abandoned 32 frames across the seal, then replayed in seven frames.
  The seventh overwrite cut the same voter before its backup root write;
  another cut during replay left the edit in backup generation 18 only.
  The final restart changed only the missing root sector. The original
  holder, a successor FUSE mount and all three cold members agreed; the
  members reported exactly seven edits, the last at index 9.

| Retained evidence | SHA-256 |
| --- | --- |
| Host FUSE recovery check list | `72612a7ef414fbfc45ab040e458c17f8251f7876ed61ae0668dd480ec2695d14` |
| QA-disk host FUSE copy manifest | `ec0b50dfcc4be72840dfb992cbd28b2c9ba2a083fa1034e05d663b4f90b6a299` |

#### Clustered software guests on `67ddb6080`

Each runner installed the same signed QA bundle into a fresh empty
store in a disconnected namespace. With three Linux voter VMs, the
virtiofs guest kept its open inode across durable overwrite, resize, and
rename; returned `EIO` without a majority; recovered in the same guest;
and handed the exact bytes back to host FUSE after a cold quorum boot.
All three reopened members agreed on three edits. The retry case killed
the leader before forwarding the protected edit reply. Guest `fsync`
recovered the edit without another commit or publication, and all three
reopened members agreed on four edits.

With separate voter processes, live virtiofs recall drained and returned
the grant without an extra edit. Stopping the guest after suppressing its
committed edit reply retained the outstanding grant and refused a
successor.

The vhost-user-blk guest verified flushed writes and a hole after a
leader cut and driver rebind. A minority direct write returned `EIO`;
the restored majority retained the unresolved grant. The lost-receipt
case cut the leader before delivering the committed write reply, retried
the exact write, and handed back to host ublk. A fresh guest then read
the ublk successor's synced block, both earlier blocks, and the hole.
The guests and voters shared one physical host.

| Installed checks | SHA-256 of check list |
| --- | --- |
| virtiofs cold and retry, voter VMs | `2cd2aca6f0d22f31497ce26d728a5803254cc327afb5eb0e3e4effe89cbc6c79` |
| virtiofs recall and lost-reply refusal, process voters | `d6579ce93368d0256d9af4bc926d775c74f4e8b5bf795abb5063be27d2f0b6e9` |
| vhost-user-blk lost receipt and minority, voter VMs | `8cf35f911d4d900f1b71c8446ec2b6a446ab43120bf5e61d9673b04ed4efd4a1` |

##### Clustered virtiofs with the packaged guest kernel

Use the existing x86-64 process-voter fixture on a disposable Linux
host with `/dev/kvm`, `/dev/fuse`, QEMU, static BusyBox and a C compiler.
From the exact revision's checkout, on private scratch with an unused
`/run/tidefs`, point both tests at the same installed profile. Use a new
output directory for each run:

```sh
for row in virtiofs-retry virtiofs-recall; do
    python3 -E -s -B -u validation/clustered-filesystem/voter.py \
        "$profile/bin/tidefsctl" "$scratch/$row" "--$row" \
        --guest-x86-kvm --guest-kernel "$profile/bzImage" \
        --guest-busybox /usr/bin/busybox
done
```

A fresh disconnected install on the QA host passed both commands with
built-in virtiofs in the signed 7.3.8 kernel. After a committed reply
was lost, guest `fsync` recovered the same edit without another commit
or publication. Live recall drained and returned the grant; the old
guest made no further edit. A host successor read the exact bytes in
both cases. These two x86-64 rows need no separately staged guest kernel
or module. They do not replace the other ARM64 histories or qualify
independent failure domains.

| Retained evidence | SHA-256 |
| --- | --- |
| Packaged-kernel virtiofs check list | `a8c68004253e087685b4a6b32307b3254a7e33803f552ab243c6e9e1a848bcff` |
| QA-disk virtiofs copy manifest | `d04eb516a00a5a3714a71ad9f878c431ef775c3b33e27317cba00f0e216f8cb8` |

### Offline-verified `a28e9a6d7`

The producer used revision `a28e9a6d7a3354d61fd2d4526cff092ca2a5aa53`,
tree `b7caffefa0c3c07fd7ed59dbbce553bff3fdda7f`, and an unmodified Git
archive (`1c83f7c9136616d23eb8864a102fa676350dbac2da46d0e56488f9910693022e`
SHA-256). The workspace path was absent and unregistered before compilation.
The build used locked, prestaged dependencies in a network namespace with
only loopback and no substitutes during compilation. All three native
outputs had the same derivation and output paths as `67ddb6080`; their
recursive contents verified and the native export matched byte for byte.
They were reused, not independently rebuilt.

The first packaging attempt stopped at its memory preflight before import.
The retry ran without build jobs. The repository producer prepared the
canonical bundle, and a disconnected empty-store receiver verified 42 paths
(410,752,584 NAR bytes), ran `tidefsctl`, and matched both native modules to
Linux 7.3.8. Both the unsigned input and the valid QA signature for a
revision other than the one selected by the receiver were refused before
store import. The disposable QA signer is not an approved release signer.

| Record | SHA-256 |
| --- | --- |
| Manifest | `98b921f4d733c64ecbccbe9bde53f73ce759a0619b11add3a2a2874c1a72dad7` |
| Compressed transfer | `03df50551dcc70208f26f9496f07169dfaad8934c0ed7c89276626031279bdf6` |
| Installed `tidefsctl` | `8eeecec3138fdc6d396087f48c42abb96f6f02019277c390b1f0244711e24bdf` |
| Bundle check list | `c4946eb6b5860436ffc75bd704b6068f25b67b6ea09f71efa5b193762ccacc72` |
| Receiver evidence check list | `9320df8014e7cd4ff45279e588fe1cb6df0dc0493b447a210f3b84ce01e55491` |
| QA-disk metadata manifest | `3353c2745139912de18f79aafa3099b9065f55edb1a186ace93b2409b9b4946b` |

This records only package production and installation. The older proof and
carrier evidence is not evidence for this revision, and runtime changes
after this revision are not in the bundle.

#### Emulated NVMe recovery on `a28e9a6d7`

A fresh, disconnected install used the exact QA bundle above. The
fixture came from the same unmodified source archive; the CLI and Linux
7.3.8 kernel hashes matched the receiver record. The existing external
boot runner killed the whole QEMU process after the durable FUSE rename
and ublk flush, and again after persisting partial filesystem and volume
records. A cold boot recovered the acknowledged directory entry and
verified the file and volume bytes. In a separate corruption control,
both reads returned `EIO` and the corrupted volume refused writable
admission. Five wrong or missing scratch-identity inputs refused before
modifying the emulated media.

The QA disk retains the boot image, serial logs, and checksummed copies
of the two captured images. Check list SHA-256:
`b721da291facddb2c7b66eb70ff8d1de318d2ee42884b9f516c952584a0c1219`.
Boot image SHA-256:
`c202150b215143f61e00d4108087bf280cfa6efc97e7e0a05245b8e5483c774f`.
QA-disk manifest SHA-256:
`6b0d45082e60dea071decfbe97c27f7244ca9fe615dbcc2548fb0cb6a86ad291`.

This used a QEMU NVMe device, not a physical power cut. The [physical
procedure](../power-cut/PHYSICAL.md) still needs an approved scratch NVMe
namespace with recorded device identity, a relay cutting host and device
power, independent serial capture, and custody of the post-cut media.

#### Core correspondence on `a28e9a6d7`

The exact source archive and its locked Cargo vendor closure ran the M2
correspondence gate in an empty private Nix store with only loopback
networking. The software tests exercised acknowledged receipt and allocator
Join histories. The generated frame vectors passed the scheduled Kôika
replay, 26 comparator cases, four hash traces, five verifier traces, and
file-backed receipt-join histories.

Rocq 9.3 compiled and kernel-checked the three changed models
`MountedFallocateReply`, `RawRelocationStaging`, and `SparseTruncate`, plus
`RawRelocationStaging`'s `RawCheckpointWindow` dependency. The existing package-closure
proofs, Verus rotation check, and production write, batch, receipt, and
software-Join blocks also passed. Two setup attempts stopped before the full
gate: one used the nonexistent `rocq chk` spelling and one omitted the
imported dependency. The corrected final run used `rocqchk` and included the
dependency; neither earlier stop was a failed proof obligation.

Evidence check list SHA-256:
`49485953f6eee1e70dd736bf673e6b20f422916e4e540f9b1d8ab1eda9af850d`.
Proof log SHA-256:
`16ed9d126d16fdb9e0a9e0cf942c61470ecf0d57f319b80ff9557dd6268f0f75`.
QA-disk manifest SHA-256:
`1227e01c3c1bf332e5fd7bb1142efad0229457b0d8ffb8e4d504d99b6f193ba4`.

This binds selected software and generated digital RTL for `a28e9a6d7`.
It is not runtime evidence for revisions after that commit, and it does not
exercise synthesis, timing, PCIe, DRAM, media, or recovery on a physical
FPGA card.

### Offline-verified `a48bf7a5c`

The producer selected revision `a48bf7a5c0c8caca3812568bdf3c88303e5a79af`,
tree `22db68f101bcbe3a8813f98f7ecbd8a8eb6696fa`, and the unmodified Git
archive with SHA-256
`71a89db2ca19b8246303c1d051a18ef1fc7d5e07dc7846297dd6be16a40f968d`.
The workspace output was absent before compilation and was built from the
locked vendor closure with substitutes disabled during the network-isolated
build. The source selected the same kernel and native-module derivations and
output paths as `a28e9a6d7`; their verified export matched byte for byte and
was reused.

The first isolated setup omitted the native closure before checking its
output paths and stopped before compiling. After that closure was imported,
the workspace compiled successfully. The combined build wrapper then stopped
at a conservative post-build memory preflight before packaging. A separate
build-disabled retry used the verified outputs. The repository producer made
the canonical bundle, and an empty disconnected store verified 42 paths
(411,190,432 NAR bytes), ran `tidefsctl`, and matched both modules to Linux
7.3.8. Unsigned input and a valid QA signature for the wrong selected
revision both refused before import.

| Record | SHA-256 |
| --- | --- |
| Manifest | `daf42a287b5d28ed69528a52cdd3abc5a8fb4e70152992aac6651719de02ee8d` |
| Compressed transfer | `87b92763ca88619d4ba9270167b1a0bd48ed79d0342565eb418abfee4894827d` |
| Installed `tidefsctl` | `fe3bcc515be9b0e0b28e4e22415e586dd062f69313c90bcb3b7382f5e1129b84` |
| Bundle check list | `ba798a6f2e320c92eea8a441e46ec3fdac10a60f4a694464b42603b4719af28b` |
| Receiver evidence check list | `187c95859f0a155de264f04de4341b56b21146e981c6b4af73276f54f148808b` |
| QA-disk metadata manifest | `360d9b53e204e901d1a34646cd634edefc749b10c6445233251d93a35af8a7fd` |

The QA key is disposable and is not an approved release signature. This
section proves package production and installation for this revision only.
It does not carry forward earlier carrier, recovery, correspondence, or
performance results.

#### Emulated NVMe recovery on `a48bf7a5c`

A fresh empty-store installation of the exact bundle above booted its own
Linux 7.3.8 kernel and installed CLI. The external-boot runner killed the
whole QEMU process after an acknowledged FUSE rename and ublk flush, then
again after persisting partial filesystem and volume records. Cold recovery
returned the acknowledged directory entry and exact volume bytes. Separate
corruption controls returned `EIO` and refused writable admission. Five
missing, malformed, mismatched, or wrong-device scratch identities refused
before modifying the emulated media.

The complete checksummed artifacts remain in the authorized QA guest. The QA
disk had insufficient capacity for another full copy, so it retains the
serial logs and media checksum manifests rather than the compressed media
and boot image. Recovery check list SHA-256:
`6c2c3435d3a488c68da2fdd287a5e7585a3a5b425b6196b2736a38d4033ea4c1`.
Boot image SHA-256:
`3d4b58160e22eb80ea1c64a08407b601534065dffe41d4781e48908f1785ffc1`.
QA-disk metadata manifest SHA-256:
`b80eae17db0835eb4e96a48a976eda1fd969276650e21c4b2b1251e6be12c985`.

This was an emulated NVMe device and does not satisfy the physical M2
procedure. It also predates the subsequent regular-file poll change on
`master`; no recovery or runtime result here applies to that later code.

### Offline-verified `702e2b5a1`

Revision `702e2b5a17137574508678cf0713721cbda2359e` (tree
`8326eb78240e8aed7d08cff78dbbaf5c4133d05b`) includes the Linux regular-file
poll change on local FUSE, but not the subsequent vectored raw reads. The
workspace output was absent before the locked, network-isolated build. The
kernel and both native modules matched the prior derivations and output paths
exactly, and the verified export matched byte for byte.

The build passed. Its combined wrapper stopped before packaging at the
memory preflight. A separate install-only run used the same checksummed
outputs and verified all 42 paths (411,192,400 NAR bytes) in an empty,
disconnected store. It ran `tidefsctl` and matched both native modules to
Linux 7.3.8. Both unsigned input and signed input for a different selected
revision refused before import.

| Record | SHA-256 |
| --- | --- |
| Source archive | `dd7c33a9c09fd1c4adef82c3ea8bb11e066a591c7a8974248c2f13f15ba8bc3c` |
| Manifest | `4dc41e22dd265ad99a0e50ea34f92553441e1d66804e4fce3ee76cad532baf46` |
| Compressed transfer | `fbc58a4d705aa421caab0d7b082e1795af2d32cbd54c2f322091ef02f29758c5` |
| Installed `tidefsctl` | `d0112416d5a226c503cf71a7251e4b11b892ad271d04736f5483335851307ddb` |
| Bundle check list | `d0f1572810e1bda3e9fa9a62c66a418e95cb3ee921aa89753114520b7af13653` |
| Receiver evidence check list | `b400331f4c10ab620deac465bde15021c1fd5465b8ef2fd09c8c5b908166a7a1` |
| QA-disk metadata manifest | `894f50c159accdc4d1ccc6efd69ec2c0d874b8ce17f5021eb865537c30340e87` |

This is a disposable QA signature and an installation result for this exact
revision, not release provenance, carrier coverage, or recovery acceptance.

### Offline-verified `5c68cd976`

Revision `5c68cd9765ac3128de4f7d7dda16caacd271a252` (tree
`4037d1c6593a79629c360c8eaf4d45f28add1fcc`) includes the bounded vectored
transfer for ordinary raw reads. The workspace output was absent before the
locked, network-isolated build. This revision selected the same kernel and
native-module derivations and output paths as `702e2b5a1`; their verified
export was byte-identical. The repository producer and installer verified
all 42 paths (411,196,192 NAR bytes) in an empty, disconnected store, ran
`tidefsctl`, and matched both native modules to Linux 7.3.8. The receiver
refused unsigned input and a valid QA signature for a different selected
revision before importing anything.

| Record | SHA-256 |
| --- | --- |
| Source archive | `a6bd7587435dde08ad08546f19fa3c096b0545cffe90d7179425d67beaadea1b` |
| Manifest | `d40f4c401197c1a140969f3cf8e209be691ff304c552f832b8dbd1d388ed9570` |
| Compressed transfer | `b5562aeb1765444a770a6874e4c062baf2a1a83a9d4f945186c85c9b1a527e01` |
| Installed `tidefsctl` | `d44f514ce2a3f730456dae02478790ba468368e67c4ea8ed2f0373befbd2dd8b` |
| Bundle check list | `c3585148189201c39e911548c7bc73939aec7b11b11c48c7a50c38d8ef6af21c` |
| Receiver evidence check list | `cf7140820f6c76eb9b1137e7178bb4736f49eeb85b7595a2b7178e063d1a8ec9` |
| QA-disk package metadata manifest | `f211387b378f8e4c5acb16f191453d3b170b66ab8a468f5c4f14d739d154b838` |

#### Emulated NVMe recovery and changed proofs on `5c68cd976`

A second empty, disconnected store installed the same signed bundle. The
external-boot runner used its Linux 7.3.8 kernel and CLI for all nine QEMU
NVMe boots. It killed the whole QEMU process after an acknowledged FUSE
rename and ublk flush, and again after persisting partial filesystem and
volume records. Cold recovery returned the acknowledged rename and exact
volume bytes. Separate corruption controls returned `EIO` and refused
writable admission. The wrong device, wrong filesystem UUID, and missing,
malformed, or mismatched NVMe namespace identities were rejected without
mutating the emulated media.

From the same source revision, Rocq 9.3.0 compiled and `rocqchk` kernel-checked
`CachedWholeFileRead`, `MountedAdvisoryLocks`, `MountedRegularPoll`, and
`VolumeResizePublication`: the four changed models since the
`a28e9a6d7` correspondence run. That earlier full run is not evidence
for this revision.

| Record | SHA-256 |
| --- | --- |
| Recovery check list | `c966557a3f9eb6e7d9045ea5c5e76209767589b32547551bdf1e24f049bccc86` |
| Boot image | `bd6141666765793e62dfd15b5860267762dcfc45658893ad838b53bf9f66d2ac` |
| Changed-proof check list | `851a39b0c5a75b06cfd7e87ad1f75e91d3acc67a70276e49a3fee415316f7593` |
| QA-disk recovery and proof metadata manifest | `937c87490baab96a4b2a16ea105b5810bef5206a0f4b29e78e401c268180001b` |

The QA disk retains serial logs, exact proof inputs, and checksum manifests.
The compressed media, boot image, and compiled proofs remain in the QA
guest's temporary storage. These are QA signatures and emulated cuts, not
release provenance or physical M2 acceptance. No new read-path performance
or full carrier result is claimed here.

#### Local FUSE raw-member reads on `5c68cd976`

The exact QA bundle installed again in an empty, disconnected store. The
installed CLI mounted an ordinary strict FUSE pool backed by an owned
256 MiB loop block device on private tmpfs; it did not use `--file-devices`.
This used the QA guest's Linux `7.0.0-44-generic`, not the packaged kernel.
The [whole-chunk fixture](../owner-cache-scan/inline_whole_chunk.py) supplied
the byte shapes and checks, adapted to the loop-backed pool. Across clean
export and writable and read-only reimports, all 40 reads matched the
expected bytes, including subranges, sparse holes, chunk boundaries, and EOF.

A trace restricted to positioned vectored reads on each FUSE daemon
observed 14 successful `preadv` calls to that block device in each mount.
Their returns were 131,340 or 129,803 bytes, including framing. This confirms
that the mounted checks exercised the vectored raw-read path; it does not
measure its cost, assert one syscall per application read, or exercise
physical-device behavior. The first run passed the byte checks but failed
while detaching its loop. The loop's bytes matched the captured checksum
before it was detached, and a fresh run passed both the checks and cleanup.

Run check list SHA-256:
`07585124eca1d55120a1aba35e1de97aa6f483dce4dc54798f12a3a7457a5c72`.
QA-disk evidence manifest, including the oracle and traces, SHA-256:
`22d7cf28ecc19b56beb421b63b7e7a4f7fb9753f0d86b7cc6dadb1676e1eb6ae`.

#### Locked software correspondence on `5c68cd976`

The disconnected run checked the exact source archive against the pinned
Nix vendor closure and its Cargo lock. It checked the Verus rotation and
acknowledgment floor, including both rejected negative substitutions; Coq
8.20.1 checked the package-closure proofs and the nine closed producer
correspondence theorems against the production write, batch, receipt, and
software Join blocks. The clocked frame checks exercised 26 comparator
cases, four hash traces, five verifier traces, and file-backed receipt Join
histories. Scheduled Kôika replay and bad-completion fencing passed. The
same-revision changed-model and signed-install recovery records above were
verified as prerequisites, not rerun.

| Record | SHA-256 |
| --- | --- |
| Correspondence check list | `afcbeea839316a408c6a8f780defa6175c4c83e3fa873f3a22aef559954d811a` |
| Proof log | `7a7f2b92645609c6fa0666fd5ac70bf582bc15645cb2b1760716202a826bec15` |
| QA-disk correspondence evidence manifest | `23d3bf11a8e58f7b2b2a66688f62922361b74d304b56c7c08e4364d6ad574a5e` |

This was software and digital circuit correspondence. It does not qualify
physical power-loss behavior or a board, PCIe endpoint, or bitstream.

#### Installed host handoffs on `5c68cd976`

A fresh disconnected install used the signed QA package's Linux 7.3.8 kernel
and native modules for the stock offline-transfer handoff rows. The
FUSE/native VFS row cut before the backup descriptor and recovered the
selected root read-only, with exact bytes and hard-link identity through
FUSE. The native block row killed QEMU after the first acknowledged flush;
ublk recovered the pending height change, and both cold checks matched all
2,048 blocks. The ordinary raw FUSE mixed-I/O fixture cut QEMU after the
buffered, direct, and mapped writes had acknowledged sync with the mapping
still held. A cold read-only import returned the exact bytes.

Run check list SHA-256:
`4e067a08b911e1fb59913f95332663a7abe6b66e1a531de9e02492d40f8d9f97`.
QA-disk evidence manifest SHA-256:
`82221cbcb49562681e47fd1a3fb27416e16952402aaee4e1154bb8acec98d5f0`.
This covers these installed host rows, not full M3 lifecycle, physical cuts,
or performance at equal guarantees.

#### Local replacement and rebuild on `5c68cd976`

A fresh installation of the pinned QA bundle passed the paced foreground
read and the blank, interrupted-prefix, and before/after-selector mirror
rebuild rows. The rebuild checks reopened the exact data and retained
snapshot and verified a fresh writable successor. A second disconnected
install booted the packaged Linux 7.3.8 kernel and passed all six loop
lifecycle cases with ublk exclusion enabled: survivor, predecessor and
adjacent-range controls, and interrupted rebuild resume. Two further boots
passed the full six-case matrix.

Earlier runs exhausted the QA memory cap before completing the matrix.
The successful run enabled discard on the disposable lab filesystem and
ran the six named cases and each matrix repetition in separate VM boots.
Between cases in the full matrix, a test-only change removed the two
fixture images after the original assertions and a verified loop detach.
It changed no TideFS code, inputs to the assertions, or recovery ordering.

| Record | SHA-256 |
| --- | --- |
| Mirror rebuild check list | `8f7a4f6ec35e6fb4816b786c2e845feaa9c92c72342eaf23941dfa5abb96385d` |
| Packaged loop lifecycle check list | `12193466d055a5e5d16cc83ee1549ce15196fbf17933c5f80afc6290b5d1606b` |
| QA-disk lifecycle evidence manifest | `29f2f82bbc8507ebf9f861a7b8758511f0056277f05804aad68d608e033ce4dc` |

These were local virtual-media checks. They do not measure performance at
equal guarantees or qualify physical or clustered replacement.

#### Local guest sync and reset on `5c68cd976`

A fresh disconnected install passed eight local rows. The packaged x86
Linux 7.3.8 kernel booted under KVM for the named virtiofs and all four
vhost-user-blk rows. Named virtiofs recovered synced data through host
FUSE after guest loss, refused a second owner, and handed back the
filesystem after a held reset. The successor reused the scrubbed guest
memory and synced a new file without receiving stale completions. A named
ARM64 control and the pinned virtiofs in-flight successor row also passed.

Each vhost-user-blk row verified cold host ublk readback of the entire
8 MiB volume after ordinary reset, held in-flight reset, a failed member
barrier, or a failed selector write. The latter two returned explicit EIO
and recovered the expected state. A test-only scratch-path change confined
the block fixture to the private filesystem; no assertion or TideFS path
changed.

Run check list SHA-256:
`b82e7a38a6fa2460290f5638d20dac7409e562554d6ee764c5a0029e26edbd56`.
QA-disk evidence manifest SHA-256:
`d143f0d194dee7f0d71f3dcb28e2331151ab1e7d33251933c67e7e4485263833`.
These are local guest and host handoffs on one QA guest, not independent
cluster failover, release provenance, or physical-media evidence.

#### Same-host clustered filesystem on `5c68cd976`

A fresh offline install ran eight mounted rows on the packaged kernel
and native VFS module, using separately booted voters on one QA host.
The leader VM cut after successful mutation and sync recovered the exact
root. In the native owner-loss row a held TLS reply was only released after
its transport died. All three member reopens contained exactly one committed
rename. The minority refused held reads, warm positive and negative names,
stat, sync, and directory continuation in the applicable rows. STOP refused
publication of the already-staged rename. Recall admitted a FUSE successor
only after the held directory closed and the native mount drained; when the
handle was retained, replacement admission remained refused.

Run check list SHA-256:
`57c9302866ccf9d76a7ae50094a647b1eef3e013624a916c758a4bce3847c347`.
QA-disk evidence manifest SHA-256:
`6a13d063c7e86407d8410dd6a92702932659a34184fa192e6d57016ff1f79b7d`.
The VM and process cuts cover the named software boundaries, not independent
power and storage failure domains or the physical M5 gate.

#### Same-host clustered block on `5c68cd976`

A fresh offline install ran six rows with the packaged native block
module and ublk. The native writer returned its grant, ublk reopened the
exact acknowledged blocks and hole after a voter cut, and a native successor
read back the ublk write. The direct-origin row refused invalid requests and
read back exact split I/O across voter cuts. Minority reads and writes returned
EIO; control death stopped I/O without returning the grant. Authenticated
recall rejected a staged read with EIO and left its destination unchanged.

Run check list SHA-256:
`cf3620c25bf603434cfeac62deb701df2a61fff1f518352ad504ae5ce31ecedc`.
QA-disk evidence manifest SHA-256:
`a762573104156a77709153b80ab1c7276b64b6435feb9d04f65f2ed6abbc7f9f`.
These are same-host software checks, not independent-domain failure,
physical ownership fencing, or an equal-guarantee comparison.

#### Same-host clustered guest carriers on `5c68cd976`

Fresh disconnected installs of the same bundle passed six Linux guest
rows. In the raw-voter virtiofs rows the guest kept its inode through
updates and a minority, then handed exact bytes back to host FUSE. After
a leader VM died with its edit reply withheld, guest fsync recovered the
exact edit without another commit or publication. The two process-voter
controls checked recall and a stopped guest with its committed reply
lost: the drained grant returned in the former, and the successor stayed
fenced in the latter. For vhost-user-blk, the lost receipt and voter cut
recovered exact blocks through guest/ublk/guest handback. The minority
returned EIO and the healed majority retained the faulted grant.

| Record | SHA-256 |
| --- | --- |
| Raw-voter virtiofs check list | `a6852f6c6db0b9082714666e3e21f506cd96e115b722bd34d5b741e6b41d4829` |
| Guest block check list | `69850f38f47fec808a2588cc34e8c4dda63b54d253eda9f972c3614e3c77286c` |
| Process-voter virtiofs check list | `1e1297673aa532343653be32ef9e188ff1882f082d222bb2c450091229a57d14` |
| QA-disk guest evidence manifest | `72973baa3a272b12e9c8544460231454471684e21783fa8bca65fee8ccaad0a7` |

Together with the host rows above, these checks exercised all six software
carriers locally and with same-host quorum backing on this installed revision.
The physical M2 and M5 fault envelopes, on-board M6, equal-guarantee
performance, and independent M7 build and installation are not qualified.

#### Linux PCI proxy shared Pool on `5c68cd976`

The stock `gateware/frame/linux/check.sh --shared-pool --wide-ddr --profile
<verified-profile> <installed-kernel> builtin` passed December 18, 2026,
12:05:48–12:10:26 UTC. It used the exact offline install above, Linux 7.3.8,
QEMU 8.2.2 `x-pci-proxy-dev`, Verilator 5.020, and LiteX/LiteDRAM 2024.12.
The fixture ran as an unprivileged user with KVM in private mount and
network namespaces. The build tools were staged privately, not installed
on the QA host.

The wide-DDR model checked contention, function reset and reuse, and
independent link drain. It refused selection of either incorrect dataset
without activating the Pool. Across three Linux boots, both PCI functions
passed configuration checks; the first boot synced virtio-blk without
mounting virtiofs. The next two checked shared mapping, append and direct
I/O, the published temporary file, the remount write, and exact sibling
volume bytes after a cold shared-Pool reopen.

| Record | SHA-256 |
| --- | --- |
| Run check list | `9be56aaa5065a63b716951f10d4692658d787b4d802872592095ca013fa0f8e9` |
| Combined model and guest log | `9ae889888ad8b72aed18ef864482e0d5cc64d239dec15f274465b6a9cade1236` |
| QA-disk evidence manifest | `1895abce527c8c1e3b8d4c0aebfa5524968b4e9b63663372ede23c7c1d949c57` |

The archive retains commands, tool versions, logs, and tested-input hashes,
not the guest media or compiled simulator. This is a local simulation, not
physical PCIe, calibrated DDR, real link or reset behavior, or mixed-cluster
FPGA acceptance.

### Local-root proof delta on `64150fa37`

On December 18, 2026, Rocq 9.3.0 compiled and `rocqchk -silent` checked
all five local-root proof files changed since `5c68cd976`: `LivePoolStatus`,
`MountedSignedTime`, `RecoveredIngestDrain`, `SnapshotReclaimPublication`,
and `VolumeResizePublication`. The run used revision
`64150fa37d60b35e5e6381f3e25f66a1848aff64`, tree
`8ea3d158fe56f1f3eeaa5bf9a8ac22dd212e2251`, and source archive SHA-256
`4151c294133f779591f506581c7148402a5dde04899b6cf1755d6eeb94628b8a`.
The first attempt exhausted its 600 MiB cgroup allowance; the same proof
inputs passed in the retry with a bounded 1,700 MiB allowance (951 MiB peak).

Run check list SHA-256:
`42a02ba20c5345fd4d5337cfbe4e3d5b8df487dc16e489447f7a08e984f0f2a0`.
QA-disk proof evidence manifest SHA-256:
`e0a3dfb5ffd8dfb2e96df1f8b9b339bb02b298578db56091505da116bc0e8e66`.
This is an exact-source proof check, not a package build, model-to-code
refinement check, or rerun of the six-carrier baseline on the newer pin.

### Local-root proof delta on `b347e143b`

On December 18, 2026, Rocq 9.3.0 compiled and `rocqchk -silent` checked
all ten changed local-root models between `64150fa37` and `b347e143b`:
`AlignedFramingShortWrite`, `AlignedReplayAppend`, `CloneProtection`,
`DatasetPropertyRoot`, `FirstInventoryFramingPages`,
`MountedCacheImportIdentity`, `MountedRamSlots`, `OrdinaryNativeAppend`,
`SnapshotReclaimPublication`, and `VolumeResizePublication`. The run
also compiled their four prerequisites and compiled and checked
`ClusteredVolumeGeometry`, which imports the changed resize model.
Source archive SHA-256 matched the signed QA install's source archive:
`d9ad1c9c93ef83c0b56547a794213193e6c0ef57c36e54665cb9107cd66db4bd`.

Run check list SHA-256:
`a4a7ff4061ae9a80fa49c79d1c0a6ed6eeb048bfde946887b5f48a831d087cdf`.
Proof transcript SHA-256:
`9843ab16f7432aeef7aad65c751e0a15cf597b9c8ae255f95ce6e619f4fc4faf`.
This checks the models and their dependencies, not runtime refinement
or the complete software and circuit correspondence gate.

### Disconnected QA install on `4252b6835`

On December 18, 2026 the stock producer built the workspace and both
native modules from clean revision
`4252b6835e27de05f00757f91ebce3e90a6cfb64` (tree
`98726a710afcbd48ec7794159c44e35ba4cef1aa`). The first offline
attempt lacked build dependencies. Staging nine signed dependency roots
from the pinned graph allowed the build to complete with external
networking disabled. No older workspace or module outputs were
imported; the unchanged Linux 7.3.8 kernel was reused after verifying
its output path and image hash. Both new modules matched its release.

A separate empty receiver, with external networking and builds disabled,
refused unsigned and signed wrong-revision bundles without importing
anything. With the local QA signature and correct revision, it verified
all 42 closure paths and installed the profile.

| Record | SHA-256 |
| --- | --- |
| Source archive | `caf2f91c1b60b68d4a08d174aa681530fb8a00cdf478c642e748ab4b81296c33` |
| Bundle transfer | `7a7e9647239248c27c2c7181bd53098899b6c70781065a4e79b7003b4e098d52` |
| Package check list | `09cb4135c751ebb3210136879e2c74df501097be3c780d6330c7d9acf0c73102` |

The QA bundle and logs remain in `exact-4252-stock-staged.8dwptO` on the
QA guest. This verifies installation, not an independent rebuild, release
signing, or recovery and carrier behavior on this pin.

#### Installed recovery boundary on `4252b6835`

On December 18, 2026 two fresh disconnected receivers verified the
same stock QA package. The unchanged nine-boot NVMe rehearsal recovered
the acknowledged FUSE replacement and ublk flush after a second QEMU
cut during recovery. Both corruption reads returned `EIO` and refused
writers; all five media identity controls were refused without writing.

The nine-boot native VFS test used the installed kernel, CLI and
profile module. After ordinary rollover, native read-only and
range-write imports refused both mixed selector orders, a single
surviving reclaim selector and a settled reclaim pair. Each refusal
left the whole member unchanged. The unmarked control and the cold
reopen after restoring ordinary selectors verified the exact file data.

| Record | SHA-256 |
| --- | --- |
| NVMe rehearsal check list | `500f69c604f8fc59132dc3350e4fb58cc0949eb8bb33fd12b76917ebc8961a48` |
| Native reclaim refusal check list | `bc0a4fe1683c51b5cdf6fa6494e0ce26d8b2856cbc41d74dd5665e545a69021e` |

The logs and retained media remain in `4252-m2-nvme.ddovbh` and
`4252-reclaim-fence.VDPT6o` on the QA guest. The latter uses constructed,
persisted selector states; neither test qualifies electrical power loss,
guarded startup admission, a reclaim writer, or the prepared-ingest handoff.

#### Proof delta on `4252b6835`

Rocq 9.3 compiled and kernel-checked `RawReclaimInventory.v` and
`CacheWatch.v`, the only changed proof sources since `b347e143b`.
The archive hash and tree matched the QA package's source. The check
covers the two models, not new cache-watch runtime testing, proof to
implementation correspondence, or later pool-retention changes.

The proof log and compiled inputs remain in `4252-proof-delta.MrJNBN`.
Check list SHA-256:
`bfc8af7cc25c0f7b672947c4b0f201f29dbce68adecbb770c97e023a5165ea02`.

#### Software and circuit correspondence on `4252b6835`

The disconnected check on December 18, 2026 matched the source archive
and tree to the QA package and used the locked Cargo vendor inputs.
Coq 8.20.1 checked the package-closure models and verified that the
emitted write, batch, receipt and software Join blocks match the Rust
includes. Verus checked the production rotation-guard body and rejected
both deliberate mutations. Kôika and clocked RTL replays consumed the
vectors from the exact Rust source. The scheduled Join replay used
file-backed receipts, with controls for quarantined allocator failures
and takeover. The final circuit proof objects passed `coqchk`.

The check list and log remain in `4252-correspondence.3xITKC`.
Check list SHA-256:
`1282c113128668955404bc0340b17f409e9cb8b633d02d4385f2b291de388bbb`.
This does not prove complete Pool recovery refinement, physical media
persistence, or on-board FPGA behavior.

#### Installed local owner loss on `4252b6835`

A fresh disconnected install used the stock CLI and Linux 7.3.8 kernel
with built-in ublk. The `--owner-loss` row stopped and then killed the
owner with a request pending. FUSE `fsync` returned `ECONNABORTED` and
the blocked ublk write returned `EIO`. Fresh attachments recovered the
previously synced bytes, and the write's target remained a hole.

The `--ordinary-ublk-queue-loss stop-check` row held the named detach
worker and injected a fatal queue poll. The old descriptor was fenced
and close reported failure while it was still open. A separate boot
verified the live sibling file and the entire named volume byte for byte.
The three consoles and run logs remain in `4252-host-owner-loss.3enMQD`.
Check list SHA-256:
`7a28c681e1f2f4e7ef55730b3fc57a9cdb63a3a28bce33439048e16f805c216e`.
Neither row covers a committed mutation with a lost reply or cluster fencing.

#### Installed native host handoffs on `4252b6835`

A fresh disconnected install used the stock CLI, Linux 7.3.8 kernel
and both packaged native modules. The FUSE-to-native fixture cut before
writing the backup descriptor. Native VFS opened the exact selected
root read-only; FUSE reopened the selected bytes and hard-link identity.
The native block writer excluded the alternate name. After its first
flush succeeded, the fixture killed QEMU. Ublk found and replayed the
pending height intent; both cold readbacks matched all 2,048 blocks.

The three consoles and run logs remain in `4252-native-handoffs.hBuh0N`.
Check list SHA-256:
`5dde813349f4f4d865778acb85dd3bd4282734a63b19de35deff5f6356da7085`.
These are local VM cuts, not electrical power-loss or cluster results.

#### Installed raw-loop lifecycle on `4252b6835`

A fresh disconnected install used the stock CLI and Linux 7.3.8.
All six `loop-lifecycle-overlap` cases passed with `--with-ublk`.
The overlap refusals preserved the media and selected roster. The
adjacent mappings admitted replacement and rebuild, and the named ublk
volume reopened byte for byte after detach and replacement. The rebuild
resume row killed the owner after recording replacement identity. A
retry on overlapping media made no changes; restoring the disjoint
mapping allowed rebuild to finish with the same identity.

The console and check list remain in `4252-loop-lifecycle.MoxwhX`.
Check list SHA-256:
`3654c6dc6771d4270b15bd588582ad72c88360084f7f3cbb1f6a1dba102c9a5d`.
This was one boot with six supervised cases, not a foreground progress,
near-full replacement, physical or clustered lifecycle result.

#### Installed local guest handback on `4252b6835`

A fresh disconnected install used the stock CLI, virtiofs worker and
Linux 7.3.8 kernel. Both named virtiofs rows booted the packaged x86
kernel under KVM. Host FUSE recovered the synced bytes after guest loss.
The held-reset row handed back the filesystem to the host and then to a
successor guest, which reused the scrubbed guest memory and synced its
new file without stale completions. A second owner was refused.

All four named vhost-user-blk rows verified the entire 8 MiB volume
through cold host ublk: ordinary reset, held in-flight reset, a failed
member barrier, and a failed selector write. Both injected publication
failures returned EIO and recovered the expected state. The same test-only
block fixture path adjustment as on `5c68cd976` kept scratch on the private
ext4 mount; it did not change any TideFS path or assertion.

Logs and consoles remain in `4252-guest-handback.ykqnYs`.
Check list SHA-256:
`2168c2cf424e5e4ef03fa24b941b63cdae7c25745f707bf2bc87e3e8124b25ed`.
This run did not include ARM64, independent cluster failover or physical
power loss.

### Disconnected QA install on `d3db7e519`

Source `d3db7e519146d146c77dabc40d733427a8013897`, tree
`abc93ed5563e4a584f698fa31b638eb97aa2f1ee`, includes the raw mirror
checkpoint, relocation and resize admission changes. The stock workspace
was built offline with no valid output at the new store path. Both
native module derivations were unchanged from `4252b6835`; each offline
Nix rebuild matched its existing output. The stock Linux 7.3.8 kernel
was reused after checking its unchanged derivation and image hash.

An empty disconnected receiver with builds disabled rejected the unsigned
bundle and the signed bundle presented with the wrong selected revision
before opening the store database or installation receipt. It imported
all 42 paths for the selected revision. The transfer and check list remain
in `exact-d3db-stock-checked.ZgQLKq`.

| Artifact | SHA-256 |
| --- | --- |
| Source archive | `85c83e830077422d462d01be0868d8b8f6813f04743d4230addbd37b4eb521f3` |
| Installed `tidefsctl` | `710f19b4780fbc4ea8ea6c32263ae2e9f08b2eef9d31e12629d6b3eb17b4c927` |
| Offline transfer | `4a10566d2129a9f7378295d9ad5a89fe2b4b132f0b16170c329b9d1847f4111e` |
| Package check list | `935ab927dd472bc37d5885286a7a40f99add6615d2500180cb7df58a3a7e499a` |

This used an ephemeral QA signer. It does not establish independent
release reproducibility or inherit carrier results from `4252b6835`.

### Recovery model delta on `d3db7e519`

Rocq 9.3.0 compiled and kernel-checked the three changed proofs from the
exact archive relative to `4252b6835`: `PoolCheckpointRetention`,
`RawRelocationStaging` and `VolumeResizePublication`. The run compiled
`ReceiptedCheckpoint` and `RawCheckpointWindow` from the same pin and
also checked `ClusteredVolumeGeometry`, the resize model's consumer.
The checked models do not establish that production member I/O satisfies
their assumptions or that live recovery works on hardware.

The log and check list remain in `d3db-proof-delta.69jI0B`.
Check list SHA-256:
`e2e89d931f857ef3a4ecc99282dd1ed00de0ef776de69756aea16e1209c5f95d`.

### Installed raw mirror refill on `d3db7e519`

The disconnected stock CLI ran the exact `discard-refill` fixture on
Linux `7.0.0-44-generic` in Strict and Writeback. Both profiles filled
243,269,632 bytes on a disposable pair of 256 MiB loop members. After
syncing the discards in each of three rounds, the fixture killed the
owner before idle and reopened the same pair. It refilled to 243,531,776
bytes every round. The final cold reopen verified the whole ublk volume,
the converted 4 MiB FUSE reservation and the retained snapshot. Neither
member changed during read-only recovery.

The runner isolated `/run/tidefs` without hiding the udev state needed by
`udevadm settle`; the first setup with all of `/run` hidden refused a loop
lock before the workload could start. No assertion or product code was
changed. The successful logs remain in `d3db-mounted-mirror-refill-udev.lSG6yO`.
Check list SHA-256:
`23e1774d67c3c9e776070f5f8d981c90e474d02d4b44e3171019ac196781ac49`.
This tested owner death on a running kernel, not a VM cut, physical
power loss, or performance.

### Installed mirror inventory cuts on `d3db7e519`

A fresh disconnected install used the stock CLI and Linux 7.3.8 under
KVM. The unchanged concurrent FUSE/ublk fixture used two fresh 64 MiB
members for each VM cut. The host inspected both selector copies per
member on the stopped media, before starting the cold recovery guest.

| Cut | Member A selectors | Member B selectors | Acknowledged / issued |
| --- | --- | --- | ---: |
| Before the first inventory selector write | 2/2 | 2/2 | 812 / 813 |
| After the first inventory selector sync | 2/3 | 2/2 | 810 / 811 |

Both cold boots verified the acknowledged prefix, allowing only old or
complete new bytes for the one in-flight operation. They checked the
saved file and clone, volume rollback, and clean export. This is the
concurrent overwrite path, not the separate near-full discard interim
handoff. It does not establish physical power-loss durability.

The four consoles and logs remain in `d3db-inventory-cut-exact.GMht0d`.
Check list SHA-256:
`214c2deb63030ae9fc752fcc2bb7a87e49c55207980620c2b08ae97f4e3e6ad9`.

### Installed native rename identity on `d3db7e519`

A fresh disconnected install used the stock CLI, Linux 7.3.8 and native
VFS module. The live rename row checked vacant and occupied destinations,
no-replace, exchange, same-inode no-op and the identities of both held
inodes across replacement, including an unlinked displaced inode. After
sync and a VM cut, cold FUSE verified the post-rename namespace and bytes.

Two more cuts held the source and destination descriptors open. Cutting
before the backup descriptor selected the predecessor at generation 104;
cutting before the primary selected the replacement at generation 105.
Both cuts had exactly five staged frames. Read-only FUSE verified the
selected namespace, bytes, inode identities and link counts without
changing the member. This is a local carrier check, not physical power
loss or clustered rename validation.

The three consoles and logs remain in `d3db-native-rename.hKUaBS`.
Check list SHA-256:
`cf33bca6a955fc2791ba2b0582b2b02aeff835deb5faa7a645373c107eb790cb`.

### Installed two-cut NVMe rehearsal on `d3db7e519`

A fresh disconnected install used the stock CLI and Linux 7.3.8 on the
same emulated NVMe path as the `4252b6835` rehearsal. The first QEMU cut
followed acknowledged FUSE rename and ublk flush. The second stopped
recovery after tearing the file and volume records at offset 7,344,128
(file generation 10, volume generation 6). Another cold boot recovered
the exact acknowledged name and bytes. Corrupt file and volume reads
returned EIO and writable volume admission was denied. Five wrong-device
and identity controls refused before member I/O.

The nine consoles, boot image and compressed media remain in
`d3db-m2-nvme.3ZyEqX`. Check list SHA-256:
`d2d86b15ec4ac5ad7f805504b79fcf7465316d94a13a738cc44d8a70aefd81de`.
The fixture killed QEMU; it did not remove power from a real host or drive.

### Installed missing-member rebuild on `d3db7e519`

A fresh disconnected install used the stock CLI and Linux 7.3.8 under
KVM. The unchanged missing-member fixture cut one VM before the first
candidate write and a second after its 16th candidate `fsync`. Neither
rebuild had replied. Both recovery guests verified the live bytes and
reported the replacement pending on a degraded read-only mount. A retry
on a different target refused without changing any disk bytes; retrying
the original target completed with the same persisted replacement GUID.
After a writable successor synced new data, a separate read-only boot
verified completed status, both live files and the retained snapshot.

The eight boot consoles and both pairs of stopped member images remain
in `d3db-missing-member.BwEXgm`. Check list SHA-256:
`19792324bcc566532f28a546c0a47e8f536ef074f9c6383685f70e1c8f3db414`.
This does not test foreground progress during rebuild or loss of physical
power.

### Disconnected QA install on `6d39d4b8f`

Source `6d39d4b8f4b906cfd7ac2323e92b99158d28d783`, tree
`ce6902c3b8f98fe9c4e4455377032016c369b63f`. The workspace built offline
from the locked vendor directory, whose `Cargo.lock` matched the source.
Both native modules had the same derivations as `1ca86f8a9` and rebuilt
byte for byte. The installed Linux 7.3.8 kernel was unchanged.
No additional dependency roots were downloaded.

The disconnected receiver started with an empty store and builds
disabled. It refused unsigned and wrong-revision input before importing
any paths, then installed and verified all 42 paths. The signature used
a throwaway QA key, not the release signer. The package is in
`exact-6d39-stock.B1sUaZ`.

| Record | SHA-256 |
| --- | --- |
| Source archive | `989eecfb1f02d9f208b26a0a6e55a6b3bcce5655ec8f41f88b190441041bbf0d` |
| Signed manifest | `ccb4635c6b6aab13ea2469ccc1fd750645921f4333bfda33f4adc69bf760b9cc` |
| Transfer archive | `bbbf9db788d8c6370a85cd66b61146f2d4a8f1733cabcc53f915a7f8ba804450` |
| Installed `tidefsctl` | `2ccbe2388f4779611cf6a7776bb54db1ca2732b5492efdd61631e9ac49a28fc9` |
| Package checks | `25db06085efba86d33d53a506bd63fe28797c060cab55c5440ada6e98f3a6c50` |

Rocq 9.3 compiled and kernel-checked the two changed models from this
same archive: `IngestCompletionWorkspace` and
`SnapshotReclaimPublication`. The latter checks that complete online
mirrors preserve selected and held keys, do not advance an unfunded
cursor and do not gain additional authority at reopen. The proof
objects and logs are in `6d39-proof-delta.zQlbhl`, checks SHA-256
`ecb991e45469e1674dd8146fbafe476ac35980c63855ccef825828ccf0382f84`.
This does not establish Rust refinement, installed run-time recovery,
physical power-loss safety, or an independently reproduced release.

### Installed two-cut NVMe rehearsal on `6d39d4b8f`

The disconnected stock package and its installed Linux 7.3.8 passed the
existing emulated NVMe rehearsal. The first VM cut followed an acknowledged
FUSE replacement and ublk flush. The second interrupted recovery after
tearing the file and volume records at offset 7,344,128 (generations 10 and
6). The cold boot recovered the exact name and bytes. Deliberately damaged
file and volume reads returned `EIO`, and the corrupted volume refused
writable admission. The five wrong or missing scratch-identity controls
stopped before touching any TideFS member.

The nine consoles and stopped media are in `6d39-m2-nvme.rmkB1g`.
Check list SHA-256:
`e32d27bf5a854b0146e3eb0c31fabcb49b1f95d27ca72b41528fa56d5796ad80`.
This test does not remove physical power.

### Installed native VFS reclaim fence on `6d39d4b8f`

The disconnected stock CLI, Linux 7.3.8 and native VFS module ran the
unchanged `--ingest-reclaim-refusal-only` fixture. Both access modes
refused the reconstructed fence in both mixed selector orders, with a
lone surviving selector, and with the settled fence. The fixture checked
whole-member equality and exact readback in the unmarked and restored
controls. It did not use the optional signed ingest completion image.

The nine consoles and restored member are in
`6d39-reclaim-fence-complete.HAAIAx`. Check list SHA-256:
`c9fa8f5b829359a89986694807d06a94999504b54830bcae08bf1e8faa2c1164`.
This verifies native VFS admission, not native block or physical power loss.

### Installed local native handoffs on `6d39d4b8f`

The disconnected stock package ran five unchanged fixtures with its
installed kernel, CLI and native modules:

- A FUSE-created dataset reopened through native VFS. After a cut before
  the backup descriptor write, a cold read-only FUSE mount recovered the
  exact file bytes and hard link at generation 99.
- Native block excluded an alternate writer name and acknowledged the
  first flush with a height change pending. Cold named ublk replayed it
  and checked all 2,048 blocks before and after the replayed root was
  selected.
- Live native rename preserved the identities of the held inodes. Cuts
  before the backup and primary writes recovered generations 104 and 105,
  respectively, with exact descriptor pairs and FUSE readback.

The six consoles and logs are in `6d39-native-handoffs.QST61D`.
Check list SHA-256:
`bdc164fcaf13623e1d2654ae6368d298dd1bf199163b69cd2d826111b8b3e2d9`.
This does not cover clustered handoff or physical power loss.

### Installed local guest handbacks on `6d39d4b8f`

The disconnected stock CLI and virtiofs worker passed all eight local
cases. Named virtiofs passed x86 read-only and writable handback and
reset with a request held. The ARM64 controls used the separately
pinned guest kernel and virtiofs module; a replacement guest reused
scrubbed RAM and synced a new file without receiving stale completion.
The x86 vhost-user-blk checks verified normal flush and held reset.
Injected member-barrier and selector failures returned `EIO` and
cold named ublk verified the complete 8 MiB volume. The block fixture
changed only its scratch directory to use the private ext4 filesystem.

The 23 consoles and logs are in `6d39-guest-handback.daESO2`.
Check list SHA-256:
`63eb6464f2e09354ea6315ded75d09d345d2c3e7a2f4d552f67917085c2a4761`.
This does not qualify clustered owners, physical power loss or a board.

### Installed local host owner and queue loss on `6d39d4b8f`

The disconnected stock package ran both unchanged fixtures in the
installed kernel. Killing a host owner with a request held returned
`ECONNABORTED` to FUSE and `EIO` to ublk. A fresh owner recovered both
carriers without committing the held write. In the named ublk stop
check, a fatal queue poll fenced the old descriptor and reported a
failed close while an opener remained. Cold readback checked the live
file and every byte of the volume.

The three consoles and logs are in `6d39-host-owner-loss.qUbtgd`.
Check list SHA-256:
`1ecd4bf203f21135adfe8ed7d819817a0e6addfa8f3140279e52d319f4b9034e`.
These are local process and queue failures, not independent-node fencing
or physical power loss.

### Disconnected QA install on `727428d27`

The source is `727428d2756466584a56137d6c7ff311ecf750ef`, tree
`5d00b2cc8654b25896f08084f57ca76931ed42a6`; source archive SHA-256
`daa0b60b6bcfea7ae3c001cf5c2bf1e07a668e3d10cd82af904402064fe24297`.
The offline producer used the verified locked Cargo vendor tree and
built fresh workspace, VFS and block outputs. The packaged Linux 7.3.8
kernel was unchanged. No additional cache roots were downloaded.

With builds and substitutes disabled, the empty disconnected receiver
refused the unsigned bundle and a wrong selected revision before import.
It installed all 42 closure paths from the verified QA-signed bundle.
The CLI, kernel and both installed module hashes were checked. This is
not a release signature, independent rebuild, or carrier behavior result.

The receipts and bundle are in `exact-727428-stock.BfsvVF`:

| Artifact | SHA-256 |
| --- | --- |
| QA bundle manifest | `7bc141f018bba105b7cb75683ac8860225d19feff6bee1fd4640968b34b4bfbe` |
| Transfer stream | `19979e4d8900a6543e83b09899d5c9eba6e230cbf7cb131830c34e85d5bd412f` |
| Package check list | `173168f8f99c1c996eef31709995239bf69e3cb2cb2b79d7caddfb49aeba1826` |

### Installed two-cut NVMe rehearsal on `727428d27`

The disconnected stock CLI and packaged kernel ran the unchanged NVMe
fixture. Five wrong scratch identities were refused before member I/O.
The first VM cut followed an acknowledged FUSE rename and ublk flush.
The second cut interrupted recovery with an incomplete successor at
byte 7,344,128 (filesystem generation 10, volume generation 6). A fresh
boot recovered the exact acknowledged bytes. Damage controls returned
`EIO` on both carriers and refused the damaged writable volume.

The nine consoles and receipts are in `727428-m2-nvme.b3JJI5`.
Check list SHA-256:
`fa25bd2d20548463408ec4f716734ce86b5c3b1f71049acb4cc9e2701d319b18`.
Both cuts stopped a VM, not the physical NVMe device or host.

### Installed mounted volume rollback on `727428d27`

The disconnected stock CLI ran the unmodified complete-mirror rollback
fixture on two 16 MiB loop members per profile, with host FUSE and ublk
on Linux `7.0.0-44-generic`. With the target volume attached, rollback
was refused and the volume remained exact. With the target detached,
Strict and Writeback each alternated between distinct retained snapshots
8,192 times, reaching generation 8,198. Fresh read-only import verified
all 16 MiB of the selected volume through ublk, the synced FUSE guard,
and the original snapshot identities and scrub results. Neither member's
whole-image hash changed during the read-only check.

| Profile | Guest artifact directory | Check list SHA-256 |
| --- | --- | --- |
| Strict | `727428-mirror-rollback-strict.uIR9jc` | `8d78c51b07858ff5802c1d72d2f1d099852a1d2ffad60db55d0d6f9e2c7c6d1d` |
| Writeback | `727428-mirror-rollback-writeback.CPU4Q1` | `2957c7e4fd38895ece16e345d296768f3aeec348142e1f671c9461ffe2834b61` |

This covers cold reopen after export, not interruption during rollback,
clone turnover, or performance.

### Installed native VFS reclaim fence on `727428d27`

The packaged CLI, kernel and changed VFS module refused both mixed-member
orders, the lone marked survivor, and the settled marked state in native
read-only and writable imports. Those refusals did not change whole-member
bytes. The unmarked and restored controls recovered the exact file.

The nine consoles and receipts are in `727428-reclaim-fence.1RO8xe`.
Check list SHA-256:
`94cc293776281d5bb1c6efcbb2d6a1c26a8c94881a5b4602b0466a8406d76e7b`.
This did not use the optional signed ingest image or exercise native block.

### Changed recovery models on `727428d27`

In a disconnected guest namespace, Rocq 9.3 compiled and kernel-checked
`RawReclaimInventory`, `RetainedSnapshotScrub` and the latter's importing
model, `SnapshotScope`. The runner matched the source archive and tree
before compiling and retained the tool and proof input hashes. These
checks do not qualify the corresponding runtime paths.

The logs and compiled models are in `727428-proof-delta.15qlgB`.
Check list SHA-256:
`55b1e3b346c13570f1241ec311e8c7ee4ff0c6aaffe02e459521bb10899bc9d0`.

### Installed native block publication faults on `727428d27`

The installed CLI, kernel and changed block module passed the unchanged
fault fixtures. A reservation write error left the whole image unchanged.
A receipt witness write error left the normal selections unchanged and
cold ublk recovered all 2,048 predecessor blocks. Errors writing either
rollover selector fenced the native writer; cold ublk verified all 896
acknowledged writes, the retained clone, and the retained snapshot.

The eleven consoles and four injection configurations are in
`727428-native-publication-faults.UsXBWd`. Check list SHA-256:
`368b8559c6f09ed336d0a74ba1add8cacda87e4e3d9955fd7371be5d32407497`.
This covers local QEMU fault injection, not physical power loss.

### Installed local guest handbacks on `727428d27`

The disconnected stock CLI and virtiofs worker passed all eight local
cases. Named virtiofs verified x86 read-only and writable imports,
held-request reset, and cold FUSE handback. The ARM64 controls used a
separately pinned guest kernel and virtiofs module. The replacement
guest synced a new file using the same scrubbed RAM. The x86
vhost-user-blk controls passed normal flush and held-request reset.
Injected member-barrier and selector faults returned `EIO`; cold named
ublk verified all 8 MiB. The block fixture changed only its scratch
location to the private ext4 filesystem.

The 23 consoles and logs are in `727428-guest-handback.mRTH7B`.
Check list SHA-256:
`a75ecab4c7e979b4c41c5c10b4f4d2757d36a1d82b1d5fe64f08447e0d391784`.
These are local guest results, not clustered or physical acceptance.

### Installed local loop lifecycle on `727428d27`

The packaged CLI and kernel ran six real loop cases in a fresh guest.
Replacement refused overlap with either the survivor or predecessor;
rebuild refused overlap with the survivor. The refusal cases checked
unchanged backing bytes. Both operations accepted adjacent ranges.
Rebuild resumed with the same candidate identity after interruption and
rejected its remapped overlap in between. Fresh mounts recovered the
acknowledged files and exact ublk image at the applicable boundaries.

The console, expected and observed rows, and checked model inputs are
in `727428-loop-lifecycle.z4TR7R`. Check list SHA-256:
`8704e6ff142ab8426ba68f84ef9aa05365b9085adcbe0f84c217e0304788a07a`.
This covers Linux loop ranges in a guest, not physical media or quorum.

### Installed same-host native block on `727428d27`

The changed installed block module wrote two blocks, then all three
voters were cut and reopened. Named ublk recovered both writes and the
zero hole, synced a third write, and returned its grant. A fresh native
attachment recovered the exact data and committed its own grant return.
The two separate minority cases returned `EIO`. The reader returned its
grant only with restored quorum, drain and fence evidence. The uncertain
writer retained its grant, and a fresh writer was refused after quorum
returned.

The 26 logs are in `727428-cluster-native-block.3pG1c4`. Check list
SHA-256: `a1d119d54ca941af9a751efee642e3f313bf0fdd5a0f72c57ad4323d76d6e6c0`.
The voters used separate kernels and journal media on one authorized
host, not independent power, storage and fencing domains.

### Installed missing-member recovery on `727428d27`

The installed CLI and kernel passed cuts before the first candidate write
and after the sixteenth candidate `fsync`, before operator reply. Both
cold imports reported pending rebuild and exposed the acknowledged data in
degraded mode. A wrong rebuild target was refused without changing any
member bytes. Resuming the recorded candidate completed rebuild. Separate
cold boots checked the live data and retained snapshot on both members.

The eight consoles and logs are in `727428-missing-member.RNHCYC`.
Check list SHA-256:
`f7eb2e8fc0667be54cb893f1df26310b1c664db675930ebe36fe1e8f30eb0388`.
These are VM cuts, not evidence of physical power-loss behavior.

### Installed native block reply loss on `727428d27`

The unchanged relay delivered the first write reply and withheld the
entire second reply. The fixture cut the leader and recovered the second
write's exact committed receipt from the surviving quorum. The relay saw
two data submissions total. Both native holders read the exact data and
returned their grants at committed indices 7 and 10; the cut voter also
reopened its own journal.

The nine logs are in `727428-native-reply-loss.liB2a6`. Check list
SHA-256: `86d688e4ca0186e97ad09b5818e21f8e8900f25eb417a8e04ff04a5175bcfffe`.
The three Linux voters ran on one authorized host. This is not a physical
owner cut or independent-node fencing acceptance.

### External NVMe boot rehearsal on `11df69af9`

Using the same verified QA package as the installed raw-erasure and
clustered block runs, the [namespace-guarded fixture](../power-cut/PHYSICAL.md)
refused the wrong filesystem UUID, missing device, missing and zero WWID,
and a clone with the same filesystem UUID but a different namespace WWID.
All refusal boots left the scratch and clone images unchanged. The selected
namespace recovered the acknowledged rename and volume flush after a VM cut
and a second VM cut during recovery. In the corruption boot, file and volume
reads returned `EIO`. The fresh FUSE refusal was read-only; only ublk tried a
fresh writer. See the [corrected fixture run](#external-nvme-rehearsal-with-a-fresh-fuse-writer-check)
for explicit writable FUSE refusal on the same installed runtime.

The rehearsal exited zero. The outer wrapper exited 1 afterward because it
compared the independently generated staged and rehearsed compressed
initramfs files byte for byte. A separate check verified that all 35 archive
entries match by name, mode, owner, link count, device fields and exact
payload. The copy in `tested-boot/` is the exact **booted** initramfs and the
installed kernel, not the independently staged initramfs. The originals,
both cut images and all nine boot logs are retained with the wrapper failure.

| Artifact in `11df69af9-m2-bench.Gc1DRt` | SHA-256 |
| --- | --- |
| Boot pair manifest (`tested-boot/BOOT.SHA256`) | `0b03c87b256efbe0a1c43e8be3e6626b06b5242809b45afa506dfb23dddb11c9` |
| Checked evidence (`checks-final.sha256`) | `94ea1e6688ec1a95eacf94d717fbb9ece2a237e64da09603eecc0e3ddaca2acf` |

Before a physical run, identify and authorize the sacrificial NVMe namespace,
record its serial, firmware, WWID and ext4 UUID, and verify independent console
capture and power removal to both host and drive. The VM rehearsal does not
qualify those dependencies, and this QA pin is not a selected release.

### External NVMe rehearsal with a fresh FUSE writer check

The corrected fixture retained the read-only FUSE control and also tried
`--canonical-edit` on the same damaged member. The exact `11df69af9` QA
runtime was imported offline again, with all 42 closure paths and hashes
matching. Only the two fixture files differed from the archived source;
there was no runtime or format change.

All nine boots passed. The five wrong-device cases left media unchanged.
The two VM cuts preserved the acknowledged rename and volume flush. After
one-byte damage to each copy, live FUSE and ublk reads returned `EIO` without
changing the destination buffers. Fresh read-only and writable FUSE and fresh
writable ublk refused with `DigestMismatch`, leaving no mount or exported
device and preserving the damaged copies and originals. The earlier fixture
passed without the writable FUSE marker; it is not evidence for that path.

Rocq and `rocqchk` rechecked `AuthenticatedExtentRead.a_digest_mismatch_refuses`
and `ReceiptedCheckpoint.damaged_selected_prepare_refuses_without_fallback`.
These are properties of the abstract checked read and selected closure;
the VM run, not the proofs, observed carrier admission and unchanged bytes.

The rehearsal and wrapper both exited zero. The exact booted kernel and
initramfs, both cut images and all nine boot logs are retained. The wrapper
checked the independently staged and actually booted archive entries by
path, metadata relevant to installation, and exact payload rather than
requiring byte-identical build timestamps and archive inode numbers.

| Artifact in `11df69af9-m2-fuse-writer.Ps5jk5` | SHA-256 |
| --- | --- |
| Fixture patch | `61d71d2825f0cd784d5faf99890d4f121af1aad82e74d269f1a7bf5428b206a5` |
| Exact boot pair manifest (`tested-boot/BOOT.SHA256`) | `15bce12cdab29d876029cdbe14684ca9c1ece7eb40314e8e49c0f17d2f21c74b` |
| Checked evidence (`checks-final.sha256`) | `7e36eb750d99786d6deccf2ed39cbf184edfce025486e7120adeb8e07007a0fd` |

Use the updated fixture for the bench procedure. This identified no
physical device, exercised no power relay and is not physical acceptance.

### Installed same-host clustered guests on `11df69af9`

A fresh offline receiver used the same QA bundle as the native-block run.
It verified the installed CLI, x86 Linux 7.3.8 kernel and modules, and
virtiofs worker. The voter VMs used the packaged x86 kernel; the actual
guests used the separately pinned ARM64 kernel and BusyBox, with its
pinned virtiofs module for the filesystem rows.

| Row | Observed result |
| --- | --- |
| Virtiofs cold | The guest kept its inode through durable overwrite, resize and rename. A minority returned `EIO`; the guest recovered and host FUSE received the exact bytes. All three journals and members agreed. |
| Virtiofs retry | The leader died before the edit reply arrived. Guest `fsync` recovered the exact edit without another commit or publication; all three journals and members agreed. |
| vhost-user-blk leader cut | Two data submissions and a receipt lookup recovered the two flushed blocks and the hole. Host ublk wrote and synced a third block; a new guest read all three and the hole. |
| vhost-user-blk minority | The minority write returned `EIO`, and the healed majority retained the faulted writer grant. |
| Virtiofs recall | The pending write did not finish before guest stop. Recall returned the drained grant, and the successor kept exact bytes. |
| Virtiofs stopped with committed reply lost | A committed edit reply was withheld and the guest stopped. The outstanding grant remained and fenced the successor. |

All six rows exited zero. Logs and input hashes are in
`11df69af9-installed-cluster-guests.Pp50u3`; check list SHA-256:
`c8a14b0bd9e2585ecfebbaefe216325cc7622e8c3f8d25d3a634efa7b77cc71c`.
The nested voter VMs and process voters shared one physical host. These
checks do not qualify independent power or media cuts, physical fencing,
or performance.

### Installed same-host clustered native block on `11df69af9`

A fresh offline receiver used the same signed QA bundle as the raw-erasure
run below. The CLI, boot image and both native modules matched that receipt.
Four rows used the unchanged native block fixture from `727428d27`:

| Row | Observed result |
| --- | --- |
| Handoff | Native flushed two blocks; after voter cuts and reopen, ublk read both and the hole, wrote and synced the third block, then returned the grant. Native reopened the exact state. |
| Minority read | The warm native device returned `EIO` without the majority. Its grant returned after quorum recovery. |
| Minority write | Native returned `EIO`, and a competing attachment could not get a writer grant. |
| Committed reply lost | After the leader committed, the relay dropped the reply. The bridge queried the receipt without a second data submission; grant return and exact native reopen passed. |

All four rows exited zero. Logs and input hashes are in
`11df69af9-installed-cluster-native.OhH6hb`; check list SHA-256:
`f528d8770983cbc8467e9143896ab79d96a74419318ca6f5ce32f5fdfbf1e4a9`.
The voter and native kernels ran in nested VMs on one physical host.
This does not qualify independent power or media cuts, physical fencing,
or throughput.

### Installed raw erasure recovery with one member absent on `11df69af9`

The disconnected receiver verified all 42 paths for
`11df69af96ff858fbb193f77817138a5ce23b292` (tree
`1c1b102b99cee00bcf2bcbbe3997266167ec4325`). It refused unsigned
and wrong-revision inputs before import. The kernel and two native module
outputs match `a060acde5`; both modules passed offline rebuild checks. The
workspace was built offline. The bundle used a disposable QA signer.

The [archived fixture](../mounted-ec-body-read/README.md#clean-mounted-export-with-one-member-absent)
ran through Linux FUSE on `7.0.0-44-generic`, using three 64 MiB loop
members and the two independently installed QA bundles. The prior
`a060acde5` CLI refused all three single omissions in each of Strict and
Writeback. The installed candidate returned the exact 128 KiB file on
all six cold omissions, rejected writes and let scrub report incomplete
protection without repair. Writable and rebuild admission, two omissions,
and a missing member plus damaged survivor body, receipt, export witness
or selector all refused. Full member digests were unchanged by reads,
scrubs and refusals. The restored full roster read the exact file and
passed scrub. When the old CLI published a successor to the full roster,
the unchanged but stale export witness could not authorize a subset;
the restored full roster read the successor.

| Artifact | SHA-256 |
| --- | --- |
| Package checks (`exact-11df69af9-stock.u9wiej`) | `df60c197cf7381c54a7dc783a190ff269014d9cc7901edfb7290e4f8304be251` |
| QA bundle manifest | `f89ad012cbd3663ef1d6c8506489a79cac15b1833141f5d253f744ba8ecdc603` |
| QA bundle transfer | `73b4fb9a35bb3beb4d49a149cfabe8fd34689c9a481630da0098927de49411b7` |
| Mounted checks (`11df69af9-installed-member-loss.boY0iD`) | `78dd604cbdccb16aa8a927deb2cef97830905c6a867a75b2af5b48ee3c183a21` |

The only changed Rocq module since `a060acde5` was
[`EcInterruptedDecision.v`](../../proofs/local-root/EcInterruptedDecision.v).
From the exact archive above, Rocq 9.3.0 and `rocqchk` checked the module;
`DrainedExport.no_hidden_successor`, `admit_exact_drained_export` and
`torn_or_missing_export_refuses` each had no open Rocq assumptions. The
proof relies on exact survivor evidence and on the ceiling advancing on
all original members before a later decision, with no silent restoration
of an older authenticated state. The mounted rows observe refusal and
readback, not general implementation refinement. Check list SHA-256:
`2b8baaae6ebc025c12a143ec5011e8432531f7b72e9d499f4a2e03a8fb4cf3f8`
(`11df69af9-proof-delta.QRUup4`). It binds the package and installed omission
checks. The final list includes the settled proof log, whose last line is
the digest of the original pre-footer check list.

The omission was in the import roster, not a physical disconnection.
This does not qualify interrupted publication, physical durability,
degraded writable service, rebuild, or performance.

### Frame and receipt input match on `837133f1f`

On December 19, 2026, the QA Linux guest compared the complete archived
source of `837133f1f9399619a0ba1ac12d70bfb579d8d2a4` (tree
`d470440465f4053e53ccf795b9069146fe0c6af8`) with the package archive for
the passing `a060acde5` check below. Both archive digests matched their
package records. A private mount and loopback-only network namespace
verified the same locked 331-path vendor closure without using a TideFS
binary from either package.

Offline Cargo 1.88.0 resolved the normal, build and dev dependency edges
for the canonical frame, local member and RTL replay packages on
`x86_64-unknown-linux-gnu`. After normalizing only the archive roots,
all three graphs and feature lists matched byte for byte. All 12 local
packages matched by Git tree, as did the lockfile, workspace configuration,
clocked gateware, file receipt proofs, signed-transfer proofs and exact
rotation guard checker. The audit compared 23 Git objects in total.

| Record | SHA-256 |
| --- | --- |
| Source and dependency comparison checklist | `bbe6b5bb050430f8131b4f095fd6e19679b5b7ddc68ad1659bf92e5c7206b351` |
| Earlier correspondence run checklist | `cc8a798276aae012877d4d7c06f824a5f02a6d82657c81d0a7193a20bbcb8170` |

Retained comparison: `837133f1f-correspondence-resolved.Nrzzz2` in the
QA evidence store. The comparison exited zero. Earlier attempts stopped
on namespace access or Cargo output parsing and provide no pass evidence.
The comparison supports reusing the scoped software/RTL correspondence
result below. It is not a new proof run, evidence for the changed mounted
writer, a physical power cut, or validation on the FPGA board.

### Frame and receipt correspondence on `a060acde5`

The disconnected check matched the source archive used to build the host
and guest QA package. It imported only the 331-path locked Cargo vendor
closure, not the package runtime. Verus checked the production rotation
guard and rejected both deliberate mutants. Coq checked the production
write, batch, receipt and software Join blocks. The clocked checks passed
186 frame-check cases, 24 full frame hashes and 29 LiteDRAM transactions.
The scheduled Kôika replay matched the file-backed receipts, allocator
faults and takeover histories. The final circuit proof objects passed
`coqchk` with the four reported obligations closed.

The check list in `a060acde5-correspondence.2EUV9Q` has SHA-256
`cc8a798276aae012877d4d7c06f824a5f02a6d82657c81d0a7193a20bbcb8170`.
This covers shared software and simulated logic, not the physical board,
DMA quiescence, a mixed cluster, or performance.

### Local guest reset and handback on `837133f1f`

A fresh empty disconnected store installed all 42 paths from the exact
`837133f1f9399619a0ba1ac12d70bfb579d8d2a4` QA bundle. This is the same
package used for the guarded M2 boot rehearsal and native VFS and block
recovery. The Linux 7.3.8 kernel and both native module payloads matched
the installed manifest. The ARM64 guest kernel, BusyBox and virtiofs
module remained separately pinned.

All eight rows passed: x86 named virtiofs import and handback, held
request reset, ARM64 held-request reset, pinned-worker replacement with
scrubbed RAM, x86 named vhost-user-blk flush, held block request reset,
and injected block member-barrier and selector failures. The block
faults reported `EIO` and fresh named ublk reopened the exact data.
The existing scratch-only fixture adjustment placed the block members
on private ext4. No product binary or guest protocol was modified.

The 23 consoles and associated evidence are retained in VM102's
`837133f1f-guest-handback.TsQRzn`; check-list SHA-256:
`0ae114219a994f770a6ec9c7d046abd0f6c28e1ec62cb1680857e439d3043b79`.
Virtiofs worker SHA-256:
`00c262349b04733a7587af91489ccc62051c5418779eca33b31cdf9e90958902`.
This covers local guests only. It is not independent fencing, physical
power loss, or M4 acceptance independent of M2 and M3.

### Installed local guest reset and handback on `a060acde5`

A fresh disconnected install used the same 42-path package as the host
recovery repeat. The packaged CLI and virtiofs worker passed eight cases:

- Named virtiofs verified read-only and writable x86 imports, cold FUSE
  recovery after guest loss, and held-request reset with replacement.
  The separately pinned ARM64 guest and virtiofs module also passed a
  held-request reset. The pinned-worker case synced a new file from a
  replacement guest using the same scrubbed RAM.
- x86 vhost-user-blk passed normal flush and held-request reset. Injected
  member-barrier and selector faults returned `EIO`. The host reopened
  through named ublk and checked the exact 8 MiB volume. The block
  fixture used the existing scratch-only change to run on private ext4.

The 23 consoles and logs in `a060acde5-guest-handback.szTEgF` have check
list SHA-256 `810df67ebcd8959ac5143c79c2e72fb79b76531d613d676980b0868b194a856a`.
The installed worker SHA-256 is
`00c262349b04733a7587af91489ccc62051c5418779eca33b31cdf9e90958902`.
This covers local guests, not clustered or physical acceptance.

### Installed local FUSE/native handoff on `837133f1f`

Four archived `validation/fuse-to-native` profiles ran unchanged in a
private mount and network namespace on December 19, 2026. They used the
CLI, Linux 7.3.8 kernel and VFS module from the stock QA install
of `837133f1f9399619a0ba1ac12d70bfb579d8d2a4`. The packaged kernel's
built-in ublk verified the indexed volume on the same member.

| History | Observed result |
| --- | --- |
| FUSE to native VFS | Native read back the FUSE-created file and hard link. It refused a stale digest, an absent dataset, an active writer and corrupt reachable data. |
| Acknowledged native rename | The mounted test preserved held inode identities across replacement. The VM was killed after `fsync`; cold FUSE recovered the exact names and data. |
| Cut before backup descriptor | No rename returned. With five staged frames on the member, cold FUSE selected generation 104 and recovered the original source and destination. |
| Cut before primary descriptor | No rename returned. With five staged frames and the exact successor backup, cold FUSE selected generation 105 and recovered the moved source at its replacement name. |

For both descriptor cuts, the full canonical member compared equal before
and after read-only reopen. The seven consoles and member images are in
`exact-837133f1f-native-rename.Nq0L8c`; check-list SHA-256:
`05977df18108b6686c94de0cd52be9fb6ae18a0d9332c287a5873865c7d43ce8`.
The installed carrier check-list SHA-256 is
`142c67b7f25aa4302570a9f896a215bf55102538e8e13044c246f03865301a36`.
All four profiles exited zero. These are bounded local canonical paths and
VM cuts, not an ordinary Pool performance result, physical power loss or
cumulative M3 acceptance.

### Installed native and FUSE held files on `2259ce6ea`

The `2259ce6ea2fb325d0cece82c519f27349071db9d` archive (tree
`9407cc59024ed7a835d5a033cc262eb8452c8ab0`) and a detached checkout
resolved the same four output and derivation paths. Nix compared the
workspace and both native module rebuilds against the staged outputs
on VM102. The pinned Linux 7.3.8 kernel was reused. The unsigned bundle
and the QA-signed bundle selected with the wrong revision both refused
before importing. Two empty, disconnected Nix stores each installed
all 42 closure paths using the ephemeral QA signer. The second supplied
all TideFS runtime inputs to the mounted tests.

- **Local FUSE on Linux 7.0.0-44:** Strict and Writeback matched ext4 for
  held regular-file identity, size and zero links after `create`, `mknod`
  and `link`, including reuse of the old pathname. The held `O_PATH`
  descriptor kept final size, mode and mtime after the detached writer
  closed, across attribute expiry and same-name recreation. Each fixture
  used a fresh private runtime directory and left no owner socket.
- **Native VFS and cold FUSE on packaged Linux 7.3.8:** across ten VM
  boots, the installed module and CLI matched ext4 for clean last unlink
  with a writer held, overwrite, shrink, zero extension, a later write
  after a gap, and file sync. A second held descriptor read the detached
  bytes. On native VFS the oversized resize and relink attempts refused,
  and the whole member stayed byte-identical between namespace sync and
  the VM cut despite later detached edits and syncs. Cold native and
  FUSE read only the distinct replacement from the original member and
  left it unchanged. The held-reader control also handed back cleanly.

Rocq checked `HeldRegular`, `OrphanCloseAttr`, and `NativeDetached` from
the exact archive. The module-only [unlink regressions](../ordinary-native-vfs/README.md#hold-a-writer-across-the-last-native-unlink)
remain distinct from these installed tests. Last unlink with pending
ranges, open-writer rename replacement, and the full POSIX, performance
and physical hardware gates are not qualified here. The QA signature
and same-host comparison do not qualify release signing or independent
rebuild provenance.

| VM102 evidence | SHA-256 |
| --- | --- |
| Package checks, `exact-2259ce6ea-stock.wQKMJS` | `71e338bbf7d7dd21cb45586abf142251d1f534a9f2f01c29b0761bbba7a16bc4` |
| Installed manifest | `5ddaef36eac68fd302ed6046c5059a1cb85f57cfa3367bc783a7809569d6dafc` |
| Installed CLI | `2b72a380bcad602665f725b5494e58386c253e0985e4db1dd3eca4fdbb2ea782` |
| Installed VFS module | `39d52b03d889c70dff4978dfecfb724c12b0107d7fd02e0d40415daf637a6162` |
| Mounted checks, `2259ce6ea-installed-held-files.hYaQr2` | `af2d127c6b5d92b92f805750d2aec0eb0d7179a7311956675967a7ea09c9352a` |
| Focused proof checks, `2259ce6ea-held-proof.FiJzdL` | `5a93083f45640b1136c38449a5f984be51254db8ecc3a6880a64b96b5f09ef19` |

### Installed local FUSE and native handback on `c96ff5bd4`

A disconnected x86-64 QA host built the workspace from
`c96ff5bd4eaf5d32e5b07f6fad3d085e70a269d7`, tree
`79a51c64e978484b0212f927c8ef1378dcdcd415`, with the locked vendor graph.
Nix compared the rebuilt workspace and both rebuilt native modules with the
staged outputs on the same host. The pinned Linux 7.3.8 kernel was reused.
The kernel and both module hashes match the `837133f1f` package; the CLI
and standalone FUSE daemon hashes changed. The unsigned bundle and a signed
bundle selected with an incorrect revision both refused without importing.
The bundle signed by the ephemeral QA key installed all 42 closure paths
in an empty Nix store with no network or builds; a second empty-store
install supplied the mounted tests. Neither is an independent rebuild
or a release signature.

On the VM102 Linux 7.0.0-44 host, the installed FUSE CLI passed the same
ext4-reference [held-descriptor fixtures](../fuse-zero-range-growth/README.md#unlinked-symlink-targets-on-held-descriptors)
in Strict and Writeback. Held FIFOs, pathname sockets and removed
directories kept their original identity with zero links after name reuse.
Detached symlinks kept their exact target bytes, and per-mount statistics
still matched both the Pool root and quota-limited named mount. A failed
preflight ran nothing while the staging image still held space. A first
mounted attempt passed the IPC test but the wrapper rejected residual
administration directories. The successful run used a fresh private
`/run` for each fixture and checked for leftover sockets before discarding it.
The separate held regular-file attribute work is not covered.

Using the same installed CLI and the bundled kernel and VFS module, the
[four same-member histories](../fuse-to-native/README.md) passed: native
reopen after FUSE publication (including the indexed neighboring ublk
volume), FUSE recovery of an acknowledged native rename, and FUSE recovery
on each side of the native descriptor selection boundary (generations 104
and 105 respectively). Damage, stale roots, and attempts to bypass an
active writer were refused in the reopen fixture. These are VM tests;
this pass does not extend to power loss, performance, or clustered carriers.

| Evidence | SHA-256 |
| --- | --- |
| Package checks, `exact-c96ff5bd4-stock.nXp9R4` | `32d5f339e21e9609d269fcfbe7c52d4034d3c820211b15c31a8ef955ca86b3fc` |
| Installed manifest | `c1dfb4b55e1955c116174629cf000871121b20efa135348c89827da21c5ea571` |
| Installed CLI | `eb0d52df4f567e62b944a61d68dd94e068dda13c2caf7891836e507f393daabe` |
| Mounted checks, `c96ff5bd4-installed-fuse-native.s6nepT` | `b2180e79b39d01209c58d994175e68300d2fc47249f0eec546360117fdd9ff98` |

### Installed local owner loss on `837133f1f`

On December 19, 2026 the stock QA CLI and Linux 7.3.8 kernel ran the
archived `validation/power-cut/run.py --owner-loss` fixture with built-in
ublk. The QEMU guest kept running. It stopped each owner with an open
client descriptor, observed the new request pending in the kernel, then
killed the owner. The FUSE `fsync` returned `ECONNABORTED` (103) and the
ublk direct write returned `EIO` (5). Fresh attachments recovered both
previously synced values; the failed write left its target a hole.

The fixture and wrapper exited zero. The console, media and input checks
are retained in `exact-837133f1f-owner-loss-retry.qtqD5W`; check-list
SHA-256: `38b827dd4617b5b8ea57e2ab8a245df25cace7de8ce9b746508fd9eba0170b33`.
The initial wrapper used an unsupported argument and stopped before boot.
This is local process loss before the pending operation executes, not
commit-before-reply or physical power loss.

### Combined offline host recovery on `a060acde5`

The archived `check.sh` ran twice with disposable QA keys in a disconnected
VM. Both runs recreated the byte-identical transfer stream from the
stock `a060acde5` package and verified the exact 42 paths. Each refused six
invalid inputs before import and both signed inconsistent bundles before
publishing a profile. All recovery used one fresh installed profile per run
with the packaged Linux 7.3.8 kernel and modules.

| History | Observed on both runs |
| --- | --- |
| Mounted FUSE and ublk, two guest cuts | Recovered the acknowledged rename and volume flush after cutting the VM again during recovery. Both deliberately damaged reads returned `EIO`; writable import refused. |
| FUSE to native VFS and back | Selected the exact root after a cut before the backup descriptor write, reopened read-only, and recovered the selected file bytes and hard link through FUSE. |
| Native block to ublk | Cut after the native flush with an index-growth edit pending. ublk replay recovered the exact 2,048 blocks, including the removed row, and retained them on reopen. |

The unmodified gate and all three runners exited zero on both runs. The
outer QA wrappers exited nonzero afterward because they compared module
paths at the output root with the receiver's `lib/modules` paths. The
separate binding check compared each installed path under its exact output
root and matched all four SHA-256 values, source archive, and signed
closure. The original wrapper results are preserved.

| Retained check list | SHA-256 |
| --- | --- |
| `a060acde5-offline-host-recovery.0CjBDY` (seven consoles) | `aaef29319e2ab7391156b04c68a3be7019aafeb2a5c2d569d7f432c1e07f5cc7` |
| `a060acde5-offline-host-repeat.hFlQNr` (seven consoles) | `6f172f813357f39550344162bd4ffb30671c57d6e085f1e1959c5c3cbd54b065` |
| `a060acde5-offline-host-binding.vsMT6c` | `1aca54ba32c798cc9324b4730e3fe0ec16f99b7aba6e063da7d67ac3459057d1` |

These are local carrier and VM fault histories, not physical power-loss,
cluster, performance, or independent release evidence.

### Disconnected QA install and cold erasure admission on `a060acde5`

The stock build used commit `a060acde568215593a5610cd513f0b89ed141df0`,
tree `292a2269fb171290b975458161d03ffdadb9769d`, and the default closure
and two native modules for Linux 7.3.8. The disconnected receiver imported
all 42 paths and refused unsigned and wrong-revision bundles. The QA key
is not an approved release signing key. The kernel and both module
outputs, derivations, and bytes match `cd4ca134b`; both modules passed
Nix's offline rebuild check. Only the CLI changed among the four payloads.

| Artifact | SHA-256 |
| --- | --- |
| Git archive | `0eda7424f4d64fbfa70c57bd83c82385cf689d583b9f32e874b459d5e5477884` |
| Signed manifest | `f9cd4ef48774d7d0df7af2948ff3e24fa9816e369dda5bdc91a58c9170835fb1` |
| Transfer stream | `1208907f6ca3b84ed76c8c62a47ac5e77dc34d0c81ba99779cf65018b7a005c7` |
| Installed CLI | `1f6a987f7bb8b7b68cde986a269b8cdc8b802c9da4647e258fb3f28fc627f6a5` |
| Package checks (`exact-a060acde5-stock.bOBsDt`) | `8b383976c1efaa76b1e2aa19879cbcfef0dcfa10cfff91f63a82c3b9bd5fcd23` |
| Proof checks (`a060acde5-proof-delta.7eLr1a`) | `363f2f20f2e03c6465e4f4ec708e2a4b40fe2078eaeb66c3a908cf27286df8b4` |
| Installed `cd4ca134b` control (`a060acde5-cold-ec-control.Jd1EX5`) | `8cc7c8b22fc553d2d0915d4d62ee86eba053440d0758cc1228f184329a7a74e3` |
| Installed `a060acde5` candidate (`a060acde5-cold-ec.tIYL8F`) | `4e0e4847347574665bee283f942683acb066554eff836ce886f2a1272064e3ed` |

Rocq 9.3 compiled and checked the changed `EcReadIntegrityErasure` module
from the same archive with 17 closed theorem reports. Both installers
then used the same archived [cold FUSE fixture](../mounted-ec-body-read/README.md#damage-already-present-at-import)
on Linux `7.0.0-44-generic`. Each arm used fresh raw 2+1 members, separate
Strict and Writeback cases, and all three members present. The candidate
opened read-only with one already-damaged body and returned the exact
128 KiB file; scrub reported damage without repair. The control refused
that import before mounting. Both packages refused writable import with
one damaged body and read-only import with two damaged bodies, or one
plus damage to its trailer, a receipt, or the content manifest. All
cases checked whole member hashes. Restoring the original bytes allowed
clean import, exact reads, and clean scrub.

This is not missing-member admission, a physical cut, a performance
comparison, an independent rebuild, or an approved release signature.

### Disconnected QA install on `cd4ca134b`

The stock build used revision `cd4ca134bc5ef3221c99e958e1cb26cb7275f748`,
tree `615dc482fee304291a387dea2cfb7499068ed1f6`, and source archive SHA-256
`817fa1dc2b2301d388b87eb8fbff92c68ff6f4ec6a95fa198ba9cb678e7b7ca2`.
The receiver installed 42 verified paths in an empty disconnected Nix
store. Unsigned and wrong-revision bundles were refused before import.
The new CLI SHA-256 is
`f2734b7cbd2011c3bfb19ae1cf46da45dd9d307fc145cd0b45600097782e63bc`.
The Linux 7.3.8 kernel and both module outputs and derivations matched
`c328be6ff`; Nix checked both module rebuilds offline. The locked
vendor closure was unchanged and staging fetched no dependency roots.
This used a local QA key, not an approved release key or independent rebuild.

| Artifact | SHA-256 |
| --- | --- |
| Manifest | `4f382d5c1a9ab02480710b3d9a9dedd154b4ccee9751951affb20f92dfa454d7` |
| Transfer | `6ed86d63a056fdeb5d82a3b3781ae8c7b3b51d39b36fd41ec0804510b3e765db` |
| Check list, `exact-cd4ca134b-stock.HmOMv3` | `fa85081a7322247de035b3461c5bde15a6c3b119923910fcffc5417398ecc6f8` |

Rocq 9.3.0 and `rocqchk` checked all four changed models:
`AtomicInlineCut`, `EcReadIntegrityErasure`, `IndexedSegmentRead`, and
`SnapshotReclaimPublication`. The check reported 39 closed theorems.
The check list in `cd4ca134b-proof-delta.tLtvPB` has SHA-256
`88c7926fce7113b5c2744b499a1c5303a32afc3dcc19c3782b1802308d2df352`.

#### Installed mounted erasure read on `cd4ca134b`

On Linux `7.0.0-44-generic`, the freshly installed CLI ran the
[raw 2+1 fixture](../mounted-ec-body-read/README.md) in both Strict and
Writeback FUSE. Each mode read the full 128 KiB file exactly after one
shard body was damaged on a live read-only mount. Scrub reported damage
and did not repair. Two damaged bodies, or one damaged body with a
malformed trailer or damaged placement receipt, returned `EIO` with
the caller buffer unchanged. Reads and scrub changed no member bytes.
After restoring the deliberate damage, the member hashes returned to
their originals and a fresh read-only mount returned the exact file.

The check list in `cd4ca134b-mounted-ec.kkIsJY` has SHA-256
`e432e73819048cb453c3275a82b2b339b56c93e9b24c6d3bd663740110e0c0a2`.
This is not cold import with existing damage, shard repair, a timed
performance check, or a power cut.

### Disconnected QA install on `c328be6ff`

Revision `c328be6ff3da48d96828cd20b361c08ef9585574`, tree
`08d4781aa889da204d851fa8a9c37fc3f0cddc8d`, archive SHA-256
`28d00d32dbb5da5d9ffd36c2f101596a685e60e3b12108702aa4bdc8c07a5767`.
The producer built the new workspace offline from the locked vendor
closure, with no new cache roots. Both native module outputs were
rechecked offline against their unchanged derivations and matched the
prior installed bytes. The kernel was unchanged. The new installed
`tidefsctl` SHA-256 was
`e2ef99221209e59f527327e890cca466509dc8a0bd4c487b41a36148a154c9d6`.

The empty disconnected receiver refused unsigned input and a valid
signature on the unselected revision before importing all 42 verified
paths for the selected revision. The signer was a local QA key, not an
approved release key. This was not an independent-operator rebuild.

The install logs are in `exact-c328be6ff-stock.d26uC6`. Check list
SHA-256: `0be4339854eab2b5f847d2c97bbefa10aa1655631286a89f75408af8d412adcd`.

### Installed two-cut NVMe rehearsal on `c328be6ff`

The disconnected install booted the Linux 7.3.8 NVMe fixture, verified
its scratch identity before member I/O, and cut the VM after the FUSE
replacement and ublk flush had been acknowledged. A second cut interrupted
recovery. Cold imports recovered the exact replacement and volume. Both
corrupt-frame reads returned `EIO`, and writable volume admission refused
the damaged member.

The nine consoles, media and checks remain in `c328be6ff-m2-nvme.v9oGgS`.
Check list SHA-256:
`b70a71d77c4840896b6d14b73686092f69f0362a8e66174884bf2294d82becbb`.
These are VM cuts, not host and device power loss.

### Installed native Pool administration and handoffs on `77e1bc9b5`

The stock workspace was built offline at
`77e1bc9b520e4a5a49e05afb7d63c86d78213a30` (tree
`639e9dd5df84cada44a91be8682861e9e831987e`). The disconnected receiver
refused unsigned and wrong-revision inputs and verified all 42 closure
paths. Both native modules rebuilt to the previous package's outputs;
the pinned Linux `7.3.8` boot image was unchanged. A second empty
receiver installed the same QA bundle for these three local rows:

- **Kernel Pool report delivery:** With stdout sent to `/dev/full`, both
  text and JSON returned status 1 and reported the confirmed read-only
  import or export on stderr, without a panic. Import retained device
  custody and permitted the correct native mount. Export released custody
  and a new mount refused without import. Normal reports and the normal
  owner refusal cases also passed. Both read-only cases checked the whole
  member remained unchanged.
- **FUSE/native VFS:** The native writer reopened the FUSE-created inode
  and its hard link. The neighboring indexed volume was verified via ublk.
  The cut withheld the backup descriptor write after five staged frames;
  cold FUSE verified exactly the selected root, bytes, inode and hard links
  without repairing or changing the member.
- **Native block/ublk:** The fixture killed QEMU after a native flush and
  verified a pending indexed growth on cold reopen. ublk and the native
  path checked exact bytes across all 2,048 blocks of the grown volume.

| Artifact | SHA-256 |
| --- | --- |
| Package checks (`exact-77e1bc9b5-stock.dcnJ1z`) | `0fd0e12583d992bff987528eec04fa87428fe98a4a40968b3ef29fc5e5b03eb6` |
| QA bundle manifest | `df9452f262dff9e1a47717ce283a89c39472f90ea32a187bd0f9bacd6e8a1b6a` |
| QA bundle transfer | `c86c5d21b35a7d5aba52aec71e50b7aaef1bd7b18224a71e6ae80a079655865d` |
| Installed `tidefsctl` | `38342c6db1e0a79487142df2cf7d31f70978e5cf6baa943c178a4393482f6229` |
| Checks with cleanup (`77e1bc9b5-installed-native-handoffs.qbCCfJ`) | `5012099bb87486c076b64544d6ec61755228be83a6640fcb91ecc08dd5c5689b` |

All rows and the wrapper exited zero. No test loop or global `/nix`
mount remained. The default profile does not install `tidefs-pool-scan`;
this is not evidence for the standalone scanner. The signer was a
disposable QA key. These selective local histories do not qualify physical
power loss, complete M3, or performance.

### Installed clustered ublk writer reboot return on `77e1bc9b5`

A fresh disconnected receiver installed the same signed QA bundle as the
[local handoffs](#installed-native-pool-administration-and-handoffs-on-77e1bc9b5).
It matched all 42 closure paths and used its installed CLI and packaged
Linux `7.3.8` with ublk built in. Both cases used the archived
[writer reboot fixture](../clustered-ublk-cut/README.md#recover-after-the-original-ublk-node-reboots)
from `543c8f736` with no overlay. Each case recorded ten distinct Linux
boots with three separate voter VMs, each with its own 192 MiB member and
journal. The original holder reopened its unchanged ext4 state disk.

The reboot command refused in the original kernel and with a lone voter.
A competing writer received `Busy` after the original holder VM was cut.
In the expiry case the original expired leaf and wrong-key and wrong-role
reissues refused; the fixture advanced only the restarted guests' clocks.
With quorum restored, the reboot command returned grant 1 at index 8 in
both cases. A lost stdout report did not undo the return; retries recovered
the same index without opening a device. A distinct managed ublk writer
read the two original 4 KiB blocks, synced a third, verified all three,
and returned its grant. Each case required one successor write RPC.

Both rows and the wrapper exited zero. No test loop or global `/nix` mount
remained. The 39-entry check list in
`77e1bc9b5-installed-ublk-reboot.Z94qTm` has SHA-256
`f6a80787e01a41d443f683fbd089fd68b13699ae3294bac0b15583f324a074dd`.
The voters and holders shared one physical host. These cases do not
qualify independent power and storage fencing or performance.

### Installed ordinary mounted mirror volume turnover on `11df69af9`

A fresh disconnected receiver imported the signed QA bundle for
`11df69af96ff858fbb193f77817138a5ce23b292` and matched all 42 closure
paths. The [mounted lifecycle fixture](../named-ublk-geometry/offline-resize-repeat.py)
matched its development version at `e40958039`. The installed CLI served
real FUSE mounts and ublk devices on Linux `7.0.0-44-generic`. The
packaged Linux kernel and native modules were verified but not loaded.

Two independent cases, Strict and Writeback, each completed 8,192
ordinary 16 MiB volume create/delete cycles with a fresh two-member raw
mirror. The fixture synced a block to the first temporary volume and
refused deletion while it was attached. After clean owner shutdown, a
read-only reopen found only the sibling volume. It read that whole
volume, verified the synced FUSE guard, checked the retained snapshot's
inventory and scrubbed its payload. The read-only reopen left both
complete member hashes unchanged in each case. The unfixed development
control stopped at cycle 926 in both modes; it was not rerun here.

| Artifact | SHA-256 |
| --- | --- |
| Package checks (`exact-11df69af9-stock.u9wiej`) | `df60c197cf7381c54a7dc783a190ff269014d9cc7901edfb7290e4f8304be251` |
| Installed `tidefsctl` | `fa3ed5e9bc66228a7f4a8a77e2a678002a76a4bc7b51edbb19601cbe0e84772f` |
| Exact fixture | `25a50eb624ebfd718364bb9a9d32917f24f224ceae427d5323a1c6ef592767b5` |
| Checks with cleanup (`11df69af9-installed-mirror-volumes.0qgryG`) | `7673f99f0d5b8f479ae6a8bb41dee638c36c30d854f2a17daf64cce438e188f2` |

Both rows and the wrapper exited zero. No fixture loop or global `/nix`
mount remained. This checks bounded ordinary volume lifecycle and clean
cold readback, not physical interruption, rebuild, or performance.

### Installed mounted mirror clone and rename on `c328be6ff`

The disconnected install ran the revision's
[volume lifecycle fixture](../named-ublk-geometry/offline-resize-repeat.py)
on outer Linux `7.0.0-44-generic`. Each of four independent cases used a
fresh two-member raw mirror and a 16 MiB named volume, with host FUSE and
ublk. The installed native modules were not used.

- **Clone, Strict and Writeback:** Both completed 8,192 create/delete
  cycles. Duplicate creation and deletion of an attached clone refused.
  A write to the first clone left the source exact. Cold open found the
  source and no leftover clone, verified the whole source volume and FUSE
  guard, and scrubbed the unchanged retained snapshot.
- **Rename, Strict and Writeback:** Both completed 8,192 moves between
  `vol` and `parent/moved`. An attached volume and a nonexistent parent
  refused. The retained snapshot kept its identity across the moves.
  Fresh read-only open found exactly the final name and verified the
  whole volume, the FUSE guard, and the retained snapshot.

All four read-only reopens left both complete member hashes unchanged.
The 104-entry check list in `c328be6ff-mirror-named-lifecycle.g0KEEX`
has SHA-256 `6dc24a8460fb459b5eb153b9c9078aa9bb14be65b39907c5ab6d5697171ffd42`.
This is clean cold recovery after repeated mounted edits, not a cut,
physical capacity qualification, or a timed comparison.

### Frame and receipt correspondence on `c328be6ff`

The disconnected run matched the installed package's source archive and
imported only its 331-path locked Cargo vendor closure. Verus checked the
rotation guard and rejected both deliberate mutants. Coq matched the
production write, batch, receipt and software Join blocks. The clocked
run passed 24 complete frame hashes and 29 LiteDRAM transactions. The
scheduled Kôika replay matched the file-backed receipts, allocator faults
and takeover histories. The final circuit proof objects passed `coqchk`.

The logs are in `c328be6ff-correspondence.puN9wM`. Check list SHA-256:
`77cae6458fd60785929625e97890b9a09a3e08ed59efcc5675afc7d585d9d87a`.
This covers simulation and correspondence, not board behavior or complete
Pool recovery.

### Changed recovery models on `c328be6ff`

Rocq 9.3 compiled and kernel-checked the four changed modules:
`RawReclaimInventory`, `RetainedSnapshotScrub`, `VolumeResizePublication`
and `CacheWatch`, plus the transitive consumers `SnapshotScope`,
`ClusteredVolumeGeometry` and `ClusteredVolumeSnapshot`. The checker used
the exact archived source and reported 141 obligations closed under the
global context. This is a model check, not runtime or media evidence.

The inputs and logs are in `c328be6ff-proof-delta.yRD8a3`. Check list
SHA-256: `14c011e79091ac69dd07286c62a5fba5bf961d554415b4a6adc7a2e90f770a5d`.

### Installed local native handoffs on `727428d27`

The installed kernel, CLI and both changed native modules passed the
five unchanged local cases. FUSE recovered the exact file and hard
link after native VFS was cut before its backup descriptor. Native
block excluded an alternate writer name and acknowledged its first
flush with volume growth pending; cold named ublk replayed and checked
all 2,048 blocks twice. Native rename preserved held inode identities.
Cuts before the backup and primary descriptors reopened the exact
respective generations 104 and 105 through FUSE.

The six consoles and logs are in `727428-native-handoffs.VXvowR`.
Check list SHA-256:
`ef6ec6c3825faa8a00bfeee0746a036961405b5919c117f5cec1ed5bf696b57f`.
This covers local VM handoffs, not clustered handoff or physical cuts.

### Installed snapshot turnover on `6d39d4b8f`

The disconnected stock CLI passed 4,096 mounted snapshot create/destroy
cycles per profile (Strict and Writeback), using two 64 MiB Linux loop
members and no filesystem grant. After export, a fresh read-only FUSE owner read the
synced guard, scrubbed the only retained volume snapshot, and attached
named ublk to verify all 256 MiB of the volume. Both whole-member digests
matched before and after the read-only import. The host FUSE and ublk
kernel was `7.0.0-44-generic`, not the packaged native kernel.

The two-profile harness timed out after finishing Strict. Writeback
was rerun on fresh media with the same package and fixture.

| Profile | Guest artifact directory | Check list SHA-256 |
| --- | --- | --- |
| Strict | `6d39-mirror-strict-pass.FO1TwH` | `1699184edfbb86388c841b1ad9b5efa91d665af0376c803bd20d5ae0c07d256e` |
| Writeback | `6d39-mirror-writeback.1JfsQv` | `af3f635f5d160b166b0830d429e6b0824d3cdd1ac9b2803b2148257139a83740` |

This result does not cover rollback or power loss.

### Disconnected QA install on `1ca86f8a9`

The stock build selected `1ca86f8a98baa3482218215af8c5efe67dac23c1`,
source tree `83aaa8ba2ac62d781c9b3cc0a622265c6f9d9adf`. It built the
exact locked Cargo vendor directory, workspace and both native modules
without network access and checked the unchanged Linux 7.3.8 kernel
hash. No additional cache dependencies were needed. The shared Pool root
decoder changed both module derivations; their old outputs were not fed
to the new build.

An empty disconnected receiver with builds disabled rejected the unsigned
bundle and the signed bundle selected under a wrong revision before any
paths were imported. It then installed all 42 paths of the selected
QA-signed bundle and verified the runtime hashes and module vermagic.
This uses a temporary QA signer and is not an independent release rebuild.

| Evidence | SHA-256 |
| --- | --- |
| Source archive | `f875a9d86bb29535be44ff3fe77958a61a6e5fbbc72b874eee98f81511f185e8` |
| Signed manifest | `39993f0522939bd90d03a98df5c0c8e4e5c8562a80e49fa6e1c3e6a2e3164443` |
| Nix transfer | `78f0257174df957e13166271436d67824a86df6e601d7aae6a49e72c78763447` |
| Build and install check list | `29564ec7bf4753fc4f1b11926563cccafb37a1d46200b7e8486f8fbe9a74da08` |

The signed bundle and logs remain in `exact-1ca-stock-checked.xl2E9D`.

### Recovery model delta on `1ca86f8a9`

Rocq 9.3.0 compiled and kernel-checked `IngestCompletionWorkspace` and
`VolumeResizePublication`, plus the unchanged `ClusteredVolumeGeometry`
that imports the latter. The inputs match the selected source archive
and tree. This checks the models, not Rust-to-model refinement or durable
media behavior. The log and proof objects remain in `1ca-proof-delta.tls945`.
Check list SHA-256:
`d86bc3191c7399a073fdb51b1b1aed07a7014a245b75b24b838a50e69493e24d`.

### Installed local guest handback on `1ca86f8a9`

A fresh disconnected install used the stock CLI, worker and x86 Linux
7.3.8 kernel. The named virtiofs tests verified exact cold FUSE recovery
after VMM loss and held-write reset with a successor. The ARM64 virtiofs
runs used a separate guest kernel and the same installed host runtime.
The named reset and pinned-worker cases checked guest replacement;
the pinned-worker case synced a new file using the same scrubbed RAM
and reopened the filesystem through FUSE.

The four x86 vhost-user-blk runs verified normal and in-flight reset,
EIO on a failed member barrier or selector, and exact whole-volume cold
ublk handback. The only fixture edit redirected the temporary directory
from `/dev/shm` to private ext4. No product or assertion changed.

The 23 consoles and logs remain in `1ca-guest-handback.zGRcPK`.
Check list SHA-256:
`da62666caf0f4dad11f80c1557dd108bafe2402a6cf75eed9295ca9da2099202`.
These are local guest cases, not clustered or physical power-cut tests.

### Installed native handoffs on `1ca86f8a9`

A fresh disconnected install used the stock CLI, Linux 7.3.8 and both
rebuilt native modules. A FUSE-created filesystem reopened through native
VFS. After a cut before the native backup descriptor write, a read-only
reopen selected generation 99, and FUSE verified the exact file and hard
link. In the block case, the VM stopped after the first acknowledged
native flush with a height change pending. Cold recovery replayed the
intent and two ublk reads verified all 2,048 blocks.

The native rename case verified held inode identities across replacement.
Cuts before the backup and primary descriptor writes selected generations
104 and 105 respectively. Cold read-only FUSE verified the namespace,
identities and bytes in each case. These are local VM tests, not physical
power-loss or independent-node tests.

The six consoles and logs remain in `1ca-native-handoffs.AhLwmb`.
Check list SHA-256:
`c425b13fbaf25bac0bd90094e88243551df78e59243662107b0d7b86473d89d6`.

### Installed local durability on `1ca86f8a9`

The disconnected stock package and Linux 7.3.8 passed the emulated NVMe
rehearsal. QEMU stopped after acknowledged FUSE rename and ublk flush,
then again after the recovery fixture tore the file and volume records
at offset 7,344,128 (generations 10 and 6). Cold reopen recovered the
acknowledged name and bytes. File and volume corruption returned EIO and
writable volume admission was refused. All five scratch-identity controls
refused access before member I/O.

The rebuilt native VFS module refused both read-only and writable
admission on the reconstructed reclaim fence, in both mixed selector
orders and with the surviving or settled selection. The fixture checked
whole-member equality and exact reopen after restoring the original
selectors. This is the existing fence fixture, not the optional typed
completion image. Neither test removes physical power.

| Evidence directory | Check list SHA-256 |
| --- | --- |
| `1ca-m2-nvme.VxQztV` | `1ddac516e76015b9049635581add6533d033e2b6f0c498a74fbf535aab2e4b63` |
| `1ca-reclaim-fence.C1KkS9` | `eaa7b33086a9be92637e4d93db7d52028ae5d7e26010ad89084a5f6c87c2d417` |

### Frame and receipt correspondence on `1ca86f8a9`

The disconnected check matched the package source archive and used its
331-path locked Cargo vendor closure. Verus checked the production
rotation guard and both deliberate mutations were rejected. Coq checked
package-closure models and matched the generated write, batch, receipt
and software Join blocks to the Rust includes. The Rust vectors passed
186 clocked frame cases, 24 full hashes and 29 LiteDRAM transactions.
The scheduled Kôika replay checked file-backed receipts, allocator
faults and takeover. The final circuit proof objects passed `coqchk`.

The logs remain in `1ca-correspondence.Vnw4Ft`. Check list SHA-256:
`429c586a14954c284fe29354ff29715c8322de23ab9b57c352670de287d9823d`.
This does not prove complete Pool recovery or physical FPGA behavior.

### Installed same-host native block on `1ca86f8a9`

The disconnected stock package ran `validation/guest-block/native-nodes.py`
with its installed Linux 7.3.8, CLI and rebuilt native block module. Each
case used three KVM voter guests on one host and fresh scratch members.

- **Handoff:** Native returned its grant after two writes. The fixture cut
  and reopened all three voter VMs. ublk recovered both writes and the
  untouched hole, wrote and synced a third block, then returned its grant.
  A fresh native holder read the expected bytes.
- **Minority read:** After two voters were cut, the read returned `EIO`.
  The grant was returned only after the descriptor closed, the holder
  drained the disk, quorum recovered and the fence token was confirmed.
- **Minority write:** The write returned `EIO`. It did not return its
  unresolved grant, and a fresh holder was refused even after quorum
  recovered.

The three cases exited zero. Logs and exact inputs are in
`1ca-cluster-native-block-isolated.WweTHP`. Check list SHA-256:
`24ba42ac2c68b35b396fbb735e4f9ea67b27290791bbde785ea93554c460fc2c`.
This does not test a commit-before-reply cut on independently powered
nodes or physically fence an old owner.

### Installed native block reply loss on `1ca86f8a9`

The installed CLI, Linux 7.3.8 and native block module ran the
`validation/guest-block/native-nodes.py --lost-reply` case with three
voter VMs on one host. The fixture delivered the first write reply and
held all 245 bytes of the second reply until after the leader VM was cut.
The relay recorded a receipt exchange with a surviving voter and only
one data submission per write. The original holder finished and
returned its grant. After the old voter rejoined, a fresh native holder
read the exact data and returned its own grant.

The relay, voter and consumer logs are in `1ca-native-reply-loss.jXJwrc`.
Check list SHA-256:
`3f2b464bea75ec466b66645dc47f1213db4e36d9f89f944d64e4b1aec43e336d`.
The reply cut is a same-host control, not a physical power cut or a test
of independent failure domains.

### Installed missing-member recovery on `1ca86f8a9`

A fresh disconnected install used the stock CLI and Linux 7.3.8 under
KVM. The unchanged missing-member fixture cut one VM before the first
candidate write and another after its 16th candidate `fsync`, both
before rebuild replied. Each fresh recovery boot checked the live data
on a degraded read-only mount while the replacement was pending. A retry
on the wrong target refused without changing any disk bytes. The original
target finished with the same persisted replacement GUID. After a
writable successor synced new data, a separate read-only boot verified
the completed status, both live files and the retained snapshot.

The eight boot consoles and both pairs of stopped member images remain
in `1ca-missing-member.Jn9vXg`. Check list SHA-256:
`20dd434fe2d4b940fc1f87fb432b706ca8cc8fcd7cb5976eec966fc2f4c4a339`.
This does not test foreground progress during rebuild, near-full
admission, or loss of physical power.

### Installed native block publication faults on `1ca86f8a9`

The disconnected stock package used its rebuilt native block module,
CLI and Linux 7.3.8. The existing reservation, witness and retained
rollover fixtures cut QEMU after the native writer refused the failed
lower write and fenced the attachment.

| Injected error | Cold named ublk result |
| --- | --- |
| Generation reservation refill | Exact predecessor; the failed refill left the whole member unchanged. |
| Receipt witness sector | Exact predecessor; the staged suffix changed but the three selector copies did not. |
| First rollover selector write | Exactly 896 acknowledged writes and the exact retained clone and snapshot. |
| Second rollover selector write | Exactly 896 acknowledged writes and the exact retained clone and snapshot. |

Each named volume check read all 2,048 blocks, including holes. The 11
boot consoles and four injection configurations are in
`1ca-native-publication-faults.RTPWjH`. Check list SHA-256:
`981781594370f2d72f696fa9a430e6cbc082ce2eb9dc6683f5051829186f5324`.
This verifies the current two-stage path under VM I/O faults, not a
physical power cut or a performance improvement.

### Disconnected QA install on `64150fa37`

The locked workspace built without network access after dependency staging
on December 18, 2026. Its derivation was
`x683y16x0s0kmnjw16s5hbf3k8z2n9qr-tidefs-workspace-0.421.0.drv`.
The two native modules and Linux 7.3.8 reused the prior outputs only after
all three derivations and output paths matched. The disconnected receiver
started with an empty store, refused unsigned and wrong-revision input
without importing paths, and verified all 42 paths (411,486,160 NAR bytes).
Both native modules reported the installed kernel release. This used a QA
key, not approved release signing or a second operator's rebuild.

| Record | SHA-256 |
| --- | --- |
| Signed manifest | `b74982f5f7b9a4480ef0ecbb58927eb3e0a51a33bfa468cf22141093c8e0d902` |
| Transfer archive | `1a953f2792ab3321a92e86c0560f4419bb42df81f1f44b4f229649614c381c4e` |
| Installed `tidefsctl` | `64583830cba3db3f119ff8642281dcbf1ae4c8e6b4805a0d82f4b75ae96671a2` |
| Bundle check list | `6be7d7cd38e1cfd4edb71aeba0828077a0f91d2f4a795b64f3866529751b4ab1` |
| Receiver check list | `01ccc5c84651215bc16c2a88c2535c0c68d99aee5abdd34e460e8ea851b40dca` |
| QA-disk package metadata | `ed8c3d0a808307c32dbdebacfb07416fc4aa79158ed658d182bc96a75b6212c9` |

The complete signed bundle is in QA guest scratch; the QA-disk copy contains
metadata and logs, not the transfer archive. Installation alone does not
qualify the software matrix or the physical and performance gates.

#### Installed timestamp and snapshot deletion on `64150fa37`

The QA bundle's installed CLI ran the signed-timestamp FUSE fixture and
both exported snapshot deletion profiles on Linux 7.0.0-44 in private
mount and network namespaces on December 18, 2026. The timestamp fixture
verified the minimum signed nanosecond and its neighbors on files and
directories, live and after read-only reopen.

For both Strict and Writeback, the installed `5c68cd976` control filled the
history of a fresh raw loop member. The control reported `ENOSPC` on the
1,454th cycle. The installed `64150fa37` candidate refused deletion of an
unknown name without changing the member, then logically deleted only
`vol@release` and reported handing off five reclaim candidates. The fresh
read-only FUSE and ublk attachments verified the guard file, all 256 MiB
of live volume data and holes, the surviving snapshot inventory and scrub,
and an unchanged raw-member hash across read-only reopen.

The first job's deadline interrupted Writeback after the timestamp and
Strict checks had passed. Writeback passed on a new member with the same
binaries and unchanged fixture assertions. Only the test's own loop was
retired after the timeout.

| Record | SHA-256 |
| --- | --- |
| Timestamp and Strict QA-disk archive (includes interrupted Writeback) | `8be9a278ac072a3ffe8832cbcf4f635bdf57e5f26329704110914da659594df9` |
| Writeback retry check list | `7b7ae15f9fb350e80dcef9d5017c880d77971a2d06bcf982462c43f9b3337f7f` |
| Writeback QA-disk archive | `9e1d60a3e3d627c12109ddabec3ae126e5e41149913f967c7ea511c0ac54754d` |

These are installed local checks, not physical persistence, secure erasure,
performance, or the full local and clustered carrier matrix on this pin.

#### Installed two-cut NVMe rehearsal on `64150fa37`

The unchanged external-boot fixture ran nine QEMU NVMe boots with the
signed QA package's installed `tidefsctl` and Linux 7.3.8 on December 18,
2026. A FUSE replacement and ublk flush acknowledged before the first
QEMU cut. The second cut interrupted recovery at byte offset 7,344,128
(file generation 10 and volume generation 6). Reopen verified the exact
acknowledged name and bytes. Separate file and volume frame corruptions
returned `EIO` and refused writable admission. Wrong device and filesystem
identities, and missing, invalid or mismatched namespace WWIDs, were
refused without changing the selected media.

| Record | SHA-256 |
| --- | --- |
| Rehearsal check list | `31862852e87cd0f099b95abc9a81ab95c779baf0edcc495fee7c470760842fa0` |
| Boot initramfs | `02a9ef39515945a5eca8b0aa3d955bc277c3c841df0748ba5980651202b419f4` |
| Raw media check list | `5df1e2ad5b1f54b1634fee019557709494b14fb2fd95d070eeb256610e043f09` |
| QA-disk archive (logs and checks) | `0cdde1e7fcd4139a9caf0658de5f8ffba96131902efc4963b8d168bff21faeb7` |

The boot image and compressed media remain in QA guest scratch, separate
from the earlier baseline. These are QEMU process cuts, not the physical
NVMe power-loss gate. The fixture does not exercise prepared ingest.

#### Installed two-cut NVMe rehearsal on `b347e143b`

On December 18, 2026 the stock QA bundle from
`b347e143b4122a8e9b80be43e12501e6dfcd8ee2` (tree
`57b077bfa2d6df6b514f23bc5661914f568b41d5`) imported into an empty store
with external networking and builds disabled. The receiver matched all
42 paths and the hashes of the CLI, Linux 7.3.8 kernel and both native
modules. The unchanged `--external-boot rehearse` fixture used the
installed CLI and kernel, without loading the native modules.

Of the nine QEMU NVMe boots, five refused the wrong device, wrong ext4
UUID, or missing, invalid or mismatched namespace WWID without touching
the media. The first cut stopped the VM after the acknowledged FUSE
replacement and ublk flush. The second stopped recovery at byte offset
7,344,128 (file generation 10 and volume generation 6). A cold reopen
verified the acknowledged name and bytes. Deliberate file and volume
frame corruption produced `EIO`; neither corrupt member admitted a writer.

| Record | SHA-256 |
| --- | --- |
| Rehearsal check list | `cfb4e60aa1a94514420ae6535ceb9996f2589fe6b676712a7eb4df19b0da5fe5` |
| Run transcript | `f326de438a16326aa047cc62cbfcae83bd164a3522a4739a2a5ba3023311144d` |
| Boot initramfs | `f3cd7d7669c4faed98f92316d3a478ff3a9717500a8d166a201598a978d1d298` |
| Raw media check list | `4e020a4f262782e4ed1dde8033a08141be31db89abf940621eb43868313206df` |

The nine consoles and four raw images (compression round-trip verified)
remain in the QA guest under `b347-m2-nvme.42QjSi/evidence/retained`.
This run does not qualify physical power loss or the prepared-ingest
handoff. The signature is a local QA identity, not a release signature.

#### Installed host handoffs on `b347e143b`

A fresh empty, disconnected QA receiver installed the same stock bundle
as the two-cut rehearsal. The actual kernel, CLI and both profile module
paths matched the verified package. Three unchanged fixtures passed:

- FUSE/native VFS cut before writing the backup descriptor, after five
  staged frames. Native reopened the selected root read-only; FUSE
  verified the exact selected bytes and hard-link identity.
- Native block excluded a competing name and acknowledged the first flush
  before QEMU stopped. Ublk found the pending height change, replayed it,
  and both cold checks matched all 2,048 blocks.
- Ordinary FUSE acknowledged buffered, direct and mapped I/O with the
  mapping still held before QEMU stopped. A cold read-only import matched
  the expected bytes.

The run and five consoles remain in QA scratch `b347-m3-host-exact.t1xbYc`.
Run check list SHA-256:
`8ce3b68d1e9d69b96cbc13aee815cb0bb46e664eef82cddf3d8c1df460b9d765`.
These are local handoff checks, not the full M3 lifecycle, a parity result,
independent-node fencing, or an electrical power cut.

#### Installed raw-loop lifecycle on `b347e143b`

A fresh empty, disconnected QA receiver installed the same stock
bundle as the host handoffs. Its packaged Linux 7.3.8 and installed CLI
passed all six `loop-lifecycle-overlap` cases with `--with-ublk` on
December 18, 2026. Replacement refused overlap with either the
survivor or the predecessor; rebuild refused overlap with its survivor.
The refusal checks verified unchanged media, roster and exact live and
cold data. Adjacent mapping controls passed replacement and rebuild.
The replacement control refused while the named volume was attached and
verified exact cold ublk bytes after detach and replacement. The rebuild
resume control killed the owner after recording replacement identity;
retry refused an overlapping target without writes and completed with
the original identity once the disjoint mapping was restored.

The console and checks remain in QA scratch `b347-loop-lifecycle.372N32`.
Run check list SHA-256:
`9eb6eb953b869d23156ece57ca0a48c93cb19320c9609252dc0f8987e90420b6`.
This was one packaged boot with six supervised cases, not the older
full-matrix repetitions, a foreground rebuild progress or performance
run, or physical or clustered replacement.

#### Installed native growth control on `64150fa37`

The unchanged `--sync-growth-only` fixture passed 15 KVM boots with the
signed QA package's installed Linux 7.3.8, native VFS module and CLI.
An `O_SYNC` append to an empty file and an accepted 128 KiB prefix of a
longer write across a chunk boundary survived a QEMU process cut. Native
VFS and FUSE agreed on length, bytes and nanosecond mtime and ctime.
Failing the normal selector write returned `EIO` without advancing the
writer's offset. Cold reads verified the previous state; a subsequent
writable repair selected the verified successor, and both cold readers
verified it. This is the existing one-root-per-growth control, not a
covering append fold, a performance result or a physical power cut.

Fixture checks SHA-256:
`69e65afd6fa9b4fc50eccd52f024570ba584aac191b37a4b862a5dad92fd4b54`.
QA-disk archive SHA-256:
`545860cfd212b5ea2928e8a7945d627b6ba226c54b1900e0ddcb08da79a877ab`.

#### Installed ublk serving-queue loss on `64150fa37`

The unchanged `--ordinary-ublk-queue-loss check` and `stop-check` runs
passed four KVM boots with the signed QA package's Linux 7.3.8 and CLI.
Each arm first wrote a direct ublk block and a synced FUSE guard. A data
queue poll failed with `EIO` while the block descriptor stayed open. In
the second arm, a real named detach was already in progress. The stale
descriptor refused I/O, export reported the carrier failure, and the Pool
remained active. The failed slot disappeared after the descriptor closed.
Each cold reopen checked all 8 MiB, including holes, and the FUSE guard
before clean detach and export. This does not test a cluster owner move
or cut physical power.

Fixture checks SHA-256:
`dad8a5bacebc68e4c14cc51278420e10df41c6b69ecdaa18a2c54800b3006285`.
QA-disk archive SHA-256:
`222693d25bd4c2a8b645c321588a77cbdc8f3f467f48b34fe229a44e058b4a53`.

### Installed FUSE file sync and mapping recovery on 09e2e0674

Stock QA source `09e2e06742cbf6eff8f251bcfdb1603286e6d058`, tree
`b0ac65e03d0d93366340666d6fedac7ee4b369d7`, source archive SHA-256
`a9e6a798bbb6764c5ead466a38d2f969d8df33dcf735fc77438e3c5ba37190b9`.
The workspace did not exist in the build store and was built offline with
locked inputs. The pinned Linux 7.3.8 kernel and both module identities
and bytes matched the previous package; both modules were rebuilt. A
fresh disconnected receiver verified all 42 paths. Wrong-revision and
unsigned controls were rejected before import. This used a disposable QA
signer, not a release key or an independent rebuild.

A second empty disconnected store verified 42 paths for each of the
candidate and `77e1bc9b5` packages. The archived
[`mounted-mapping-sync`](../mounted-mapping-sync/README.md) fixture used
their installed `tidefsctl` on VM102's Linux `7.0.0-44-generic`. The older
package recovered the file but returned `EROFS` on read-only `fsync`.
All six candidate rows passed. Strict refused writable shared mappings
with `ENODEV`; Writeback preserved the synced shared edits across owner
`SIGKILL` without retaining the `MAP_PRIVATE` edit. In both cache
settings the injected member `fdatasync` failure returned `EIO` to
`MS_SYNC` and the subsequent file `fsync`; cold recovery selected the
predecessor. All six candidate read-only rows accepted file `fsync`,
`fdatasync` and directory sync, refused writes and left the full member
unchanged. This is a FUSE process-loss test, not a native mount or a
physical power cut.

Rocq 9.3 and `rocqchk` checked the archived `MountedFinalSync` model.
The two file-sync properties were closed under the global context. The
model checks route selection and the handle and fence conditions for
read-only success; the mounted run does not inject a stale or fenced
read-only handle.

| VM102 artifact | SHA-256 |
| --- | --- |
| QA manifest | `795c9bdf7968e66dd134772d304a052fe5164bee90cfb34fdb8647ae21dcc783` |
| QA transfer | `f704a845c7828bcb63d8769b4a81522732ff0aaeda6883544f7fb934d257c422` |
| QA package checks | `909b5db43ba7740aa11c7b5028c69f4e4ed4e76b35979f8c4a62bc52efb54d10` |
| Installed `tidefsctl` | `612472043d2a8b480a2e86812afe447f35e937e77c2af42a1d97e771f220c147` |
| Fixture and model manifest | `71cd1f5294d843c8f787cf79044741dea57aed325c4f594a529dac9f67b3ccbc` |
| Installed checks (57 entries) | `46d8e4a9440ed6924cc22d86cde2b3219d683a68821b3fc7b1436d8c2bb3834b` |

### Portable M2 boot pair from 09e2e0674

A third empty disconnected store verified all 42 paths of the same QA
package, using its `tidefsctl` and pinned kernel. The archived staging
control produced neither a local kernel image nor a relative manifest.
The fixture from `d1471ab47` emitted `bzImage`, `boot.cpio.gz` and
`boot.sha256` without booting media in `stage` mode. Both files verified
from a relocated directory. Appending one byte to either file separately
made the documented strict check fail; restoring the bytes passed again.

The `rehearse` mode booted and retained its own output files, not a
separately built initramfs. All nine emulated NVMe boots passed: five
identity refusals with unchanged media; a cut after the acknowledged rename
and volume flush; a second cut in recovery; cold verification of the exact
acknowledged results; and live FUSE and ublk `EIO` after stored damage,
with fresh read-only and writable FUSE and fresh writable ublk admission
refused without changing the members. The fixture did not change the
cut or admission logic. The exact boot pair, nine consoles, two cut images
and wrong-namespace clone are retained. The VM rehearsal cannot qualify
physical power removal, device persistence or the bench console and relay.

| VM102 artifact | SHA-256 |
| --- | --- |
| Fixture patch against the QA source | `d5629a1a009fe2bf7f0c05aee66818e412c6221211fdcbcec7419f40bbf85ba8` |
| Exact booted pair manifest (`tested-boot/boot.sha256`) | `3013158ff4ada8fa2073ba55ac591e7f6cf0074eef548cde448b5a2645fedcf2` |
| Installed checks (40 entries) | `fdb04f83b5daa434ba7c74e36a0dc1f839ef344878c16b0df1ee28061080645d` |

### Installed managed FUSE root remount on be9dd2b85

Stock QA source `be9dd2b8574d76ceac389798a2685ebabad8968a`, tree
`def700c5cfc21d10aced5b56dd17d2b8d7b4c81d`, source archive SHA-256
`f734d92e493f2fb02b696dcc12f4600f96ddb509f2f8655f19dc93a8b16e7a47`.
The workspace built offline with locked inputs and was absent before
building. The packaged Linux 7.3.8 kernel and both module hashes match
`09e2e0674`; both modules were rebuilt. A fresh disconnected store
verified all 42 paths. Wrong-revision and unsigned inputs were refused
before import. This used a disposable QA signer, not a release key or
an independent rebuild.

The archived [sync](../owner-cache-scan/root_remount_sync.py) and
[atime](../owner-cache-scan/root_remount_atime.py) fixtures used both
installed CLIs, with independently empty `/run` for each row, on
VM102's Linux `7.0.0-44-generic`. Each package verified 42 closure
paths in the disconnected test store. The `09e2e0674` control failed
both sync rows and both atime rows at the remount, not during setup.

- **Sync:** On the old remount, ordinary `pwrite` without `O_SYNC`
  returned all 16 bytes without hitting the armed barrier. In the
  healthy control it returned success but the changed bytes were lost
  after owner `SIGKILL`. In the fixed Strict and Writeback rows the
  member `fdatasync` failure reached `pwrite` as `EIO`. The successful
  synchronous write recovered the exact changed file after the same
  owner cut, without a prior close, explicit file sync or export. Both
  async controls still returned without hitting the barrier.
- **Atime:** The fixed writable remount retained `strictatime,nodiratime`
  or `relatime` and the matching file/directory atime behavior. A
  read-only replacement did not advance either timestamp. The same
  owner remained live during replacement; fresh read-only import
  verified exact timestamps and file bytes.

Rocq 9.3 and `rocqchk` checked six closed remount-policy properties in
`MountedSignedTime` and `MountedRootWritePolicy`. These properties
cover the modeled routing; the mounted histories establish the actual
Linux effects. No hardware power cut, kernel-only cached atime behavior,
shared mapping, or named child remount was qualified by these tests.

| VM102 artifact | SHA-256 |
| --- | --- |
| QA manifest | `c1ddd30c0545ad7de579caf6cd511cd359817705f6e9173e40a3f4a7e576629a` |
| QA transfer | `0941dbe06690ab47c09685bff6ce663170b1cacef26748b2958c108a75216c45` |
| QA package checks | `f05cd8226396155f48490187dbae69d39e082f32b5f7a3233c201a0db307691b` |
| Installed `tidefsctl` | `6d27a2f61fc37f44abe895fa72c606deb34ceb2c6aa877600c8c556c09a76f95` |
| Fixture and model manifest | `4f80a4beb22ec6a74fdc1e8a9dc70f261167d80e4cac2965fa7b6d0cd56a8ab0` |
| Installed checks (37 entries) | `a94c812085994066d46e8bcca6473d710a509fc912ff1cf5c8d162fa2aa114b1` |

### Installed native mount outcome and handoffs on a1938ec39

VM102 built `a1938ec39230827c385f005ad60d5d278aff760c` (tree
`d7844dd674c765b1eb0e87c76219367dac31856e`) without network access.
The workspace output was absent before the build. No dependency roots
were fetched at staging, and both module derivations were rebuilt. The
packaged Linux `7.3.8` kernel and both module paths and bytes matched
`be9dd2b85`. An empty disconnected receiver verified all 42 closure
paths. The unsigned and wrong-revision controls refused before import.
The package was QA-signed, not release-signed.

A second disconnected receiver installed the old and new packages and
ran the unchanged `--owner-output-only` fixture from `96a109a87`. On
`be9dd2b85`, both read-only mount commands with stdout sent to
`/dev/full` had attached the filesystem but panicked and exited 101.
On `a1938ec39`, both the text and JSON commands exited 1, reporting the
completed mount and the delivery error on stderr. Mountinfo and the
exact named file confirmed the mount; the fixture checked normal
reports, blocked competing raw writers during custody, confirmed
release on export, and checked the full member hash. The two existing
`OperatorLifecycle` report-delivery properties checked closed in Rocq
9.3.0; the guest exercise, not the model, establishes the CLI outcome.
No range-write mount was run with failed stdout.

Three adjacent recovery rows passed from the same package:

- Native VFS replaced and exchanged files originally seeded through
  FUSE. Open descriptors retained their inode identities and detached
  bytes. After the acknowledged sync and VM cut, FUSE reopened the
  exact namespace and data.
- A separate cut held the backup descriptor write. Five staged frames
  and the old descriptor pair were observed. Cold FUSE reopened the
  exact selected predecessor, with the original replacement victim
  and source intact.
- The native block row reopened the pending height transition through
  ublk with all 2,048 expected blocks exact after replay.

The first wrapper omitted the neighbor ublk argument in the rename
row, so it stopped at argument validation after both mount controls.
The corrected wrapper reran the three handoffs with built-in ublk.
These are local VM checks, not physical persistence or timing evidence.

| VM102 artifact | SHA-256 |
| --- | --- |
| Git archive | `806670b4aaddd8c811efcfaeac9aa7cc34e5fd6c2d5a6007869bd4c0275d8198` |
| QA bundle manifest | `58a688003d07e9b152bccc4cbe052299a770f4c50212767be13c31a7c0a3eee0` |
| QA bundle transfer | `c203807650c7cd4dfc7f64d3242e24036473dd59a6cb18a2ad1565c2d5446f48` |
| Package checks | `1d433619b159eac05019bcf286cb3110d269509a1aa434a7069293b802991eef` |
| Installed CLI | `08c28b1dc3aa590149d16a009251c38c29b1dfc9395734e2a2c8e34167f2a004` |
| Matched mount controls (33 entries) | `9a3f982a5027b57c31a69f47d5525802f72c895d7c9af5597990595cd9feba8b` |
| Corrected handoffs (31 entries) | `dab1103839f4b773a065768c77a987df4a02c51927468ec6c373ff2ebebf1f9d` |
| Rocq report-delivery checks | `c531e9484a15fc0de0ed6f3bc1c3355227763268de124523b288cbd588487a69` |

### No-mount M2 preflight on a1938ec39

A fresh disconnected receiver verified all 42 paths of the
[`a1938ec39` QA package](#installed-native-mount-outcome-and-handoffs-on-a1938ec39).
Only the [bench fixture](../power-cut/PHYSICAL.md#check-the-bench-before-the-first-write)
changed for this run. The old initramfs rejected `preflight` with exit 2.
The new staged kernel/initramfs pair booted the phase twice, on a fresh
64 MiB image and on the original image after both QEMU cuts. Both boots
reported the exact namespace, `M2:preflight-unmounted` and `M2:exit=0`.
The entire image was byte-identical before and after each preflight.

The five identity refusals left the scratch and clone unchanged. The
four existing phases still crossed both QEMU cuts, recovered the exact
rename and volume bytes on the original image, reported `EIO` on the
corrupted copies, and refused fresh read-only and writable FUSE mounts
and a fresh writable ublk attachment of the damaged members. The run
retained all eleven rehearsal consoles and both cut images, plus the old
control. This checks the bench entrypoint, not a physical power cut or
proof of the device's persistence guarantees.

| VM102 artifact | SHA-256 |
| --- | --- |
| Fixture patch | `edd59ae371df29a5789c6a3c4e686822f459a62261f4a1e3fa4a4d4d5c790008` |
| Boot pair manifest | `b0e29dd07a2468bcb5329dd9eb491518ee2230439dede5adc30a895b92e184f3` |
| Tested initramfs | `65352503a60d0b520c65aa57f795f77e3d4cdf3b2bea79435bf2105dcec6f591` |
| Rehearsal evidence (37 entries) | `b4fb62b940dd282ef2f328c89a6bf3249774c6d2f7cfe471464193cdde32925a` |

### Installed FUSE writeback remount and rename on 15d55f849

VM102 built `15d55f849af34f25d5b5505a5140cc2ade8c9c70` (tree
`72f618a9e50853a3af680c958df90aac050ca7b2`) offline with the exact
workspace output absent. No dependency roots were fetched, and both
native module derivations were rebuilt. The packaged Linux `7.3.8`
kernel and both native module paths and bytes matched `a1938ec39`.
The QA-signed package installed in an empty disconnected receiver with
all 42 closure paths verified; unsigned and wrong-revision controls
refused before import.

On Linux `7.0.0-44-generic`, another disconnected receiver used the
unchanged `root_remount_writeback.py` fixture against both installed
packages. The `a1938ec39` control initially negotiated kernel writeback
and refused live snapshot rollback, but lost writeback after replacing
the root mount and then accepted rollback. The fixed package observed
`FUSE_WRITE_CACHE` and refused rollback both before and after root
replacement under the same owner. Both packages refused write opens on
the intervening read-only mount. Both default cache-off controls kept
ordinary writes out of kernel writeback and passed rollback; cold reopen
returned the expected bytes in each case.

The fixed Strict and Writeback sync controls still recovered the exact
acknowledged write after owner loss, returned `EIO` on a failed member
barrier, and left asynchronous writes asynchronous. The clean Strict
and Writeback rename rows returned `ENOENT` for a missing source and
recovered exact names, inodes and bytes after an acknowledged rename
and owner loss. The original wrapper passed an isolated `/run`, but the
rename fixture additionally requires a mount at `/run/tidefs`; those
rows stopped at preflight. The corrected wrapper reran both rename
rows unchanged. This package did not inject parent-read errors; the
[instrumented comparison](../mounted-rename-parent-error/README.md)
is separate evidence. Rocq 9.3.0 checked all six changed model properties
closed. No shared-mapping, physical persistence or performance claim.

| VM102 artifact | SHA-256 |
| --- | --- |
| Git archive | `d0551e0b2c08086fe3789640b1cbadccbf8a34060406ae5e5582fabb5be3bf6e` |
| QA bundle manifest | `2d234f8a62e774bc2d36ce4b363efb9a67dba50db4e8d8e695d3c78dda48fd00` |
| QA bundle transfer | `7148ef3de48b9cb0821370cb7ef41be521c6986e9eaf8b952fb79849117088af` |
| Package checks | `c0d69d3dc79958f1e1d9de97aa67843fb9ff6bb8cbbe692c2a2d5f83b5d5c193` |
| Installed CLI | `6a853e39a73090a5442e0859932baaa5f439d5c334c46742e351dc394820f16d` |
| Mounted policy controls (33 entries, including preflight failures) | `ad25c9201dddffbe0925f79163d12a79e691963aa3a67b8ad4f8884857446170` |
| Corrected clean rename (20 entries) | `606a19f3798efab1feac68fcb1e738b63f40afcaf82a502b541d5b5a00911ecb` |

### Installed native replacement and inventory on `a67641d92`

On December 19, 2026, two empty disconnected receivers installed all four
outputs from `tidefs/tidefs@a67641d9296103dd0050ab03b0043800e9c8634c`
(tree `f08cf78c94324834a32999a28a14d926a6b4ed07`). Each verified 42 closure
paths. The first refused unsigned and wrong-revision inputs before import.
The archived and detached source resolved to the same derivations. The
workspace and both native modules passed same-host `--rebuild` checks;
the stock Linux 7.3.8 kernel was reused. The CLI and VFS module changed
from `2259ce6ea`; the filesystem adapter daemon, kernel and block module
were byte-identical. The installed VFS module matched the earlier native
replacement test module byte for byte.

The second receiver booted its installed kernel and VFS module with its
installed CLI. Same- and cross-directory replacement matched the ext4
control: the old writable descriptor kept the displaced inode, and its
private writes, truncates and syncs left the moved source and the member
unchanged. After abrupt VM stops, cold native VFS and FUSE both read the
moved source. The cross-directory selector fault cases also passed for
vacant and occupied destinations, with inline and indexed manifests:
failed publication fenced the writer, quiet cold reads selected the
predecessor, and repair exposed the intact successor to both carriers.
There were 20 comparison and recovery boots and 44 fault-matrix boots.

The same installed CLI exercised scoped `dataset list`, `filesystem list`
and `volume list` with a real local FUSE owner paused by `SIGSTOP`. Each
exited 1 without rows after 5.469, 5.089 and 5.115 seconds respectively.
JSON named the selected Pool UUID and the text refusal named the Pool.
After resume and after read-only reimport, the inventories matched the
original dataset IDs, paths and types, and the mounted file bytes matched.
The offline listing also matched paths and types; it does not report IDs.
This run did not exercise the later snapshot-holds change.

| Artifact | SHA-256 |
| --- | --- |
| Package check list (`exact-a67641d92-stock.nC45hW`) | `35d9db90ad9c06f651411c114f3545cfb0a9193f92a06c9007a966600ea0b604` |
| QA bundle manifest | `072daaa9909e5d4cc53801421523a6e6ca1d4b1b20f13f25effd9950fb203550` |
| Installed CLI | `b7041c6bde542af7e751fa85c1a25913dc0f771125b1675d9d7b7b913846d19c` |
| Installed VFS module | `5b21ec42d7d7faab85113c0742a779146dfcdf428b25da7c0c7543c30c472501` |
| Receiver check list (`a67641d92-installed-replacement.VdHmem`) | `1acbd42da6e1dc7d4a1d4f603b29d90188c9f78843e9878d04204b520d1bcf32` |

Both receivers ran on the same QA host with a disposable signer. This is
not an independent rebuild, release signing, a physical power cut, or
performance acceptance.

### Installed native alias replacement and snapshot holds on `c53ee0998`

On December 19, 2026, two empty disconnected receivers installed all four
stock outputs from `tidefs/tidefs@c53ee0998e877a87531a33291ee11a92a99a1755`
(tree `9eecea6d42373a2d328db214916f1d1957329b76`). Each verified 42 closure
paths. The first refused unsigned and wrong-revision bundles before import.
The archived and detached source resolved to the same derivations. The
workspace and both modules passed same-host `--rebuild` checks; the pinned
Linux 7.3.8 kernel was reused. The kernel and block module were unchanged
from `a67641d92`. The VFS module matched the earlier diagnostic build byte
for byte; the CLI came from the new stock workspace.

The second receiver booted its installed kernel, CLI and VFS module. Both
same- and cross-directory replacement matched ext4: the destination named
the moved source, and the remaining hard link and old writable descriptor
still named the displaced inode. A synced write through that descriptor
changed the backing member. After an abrupt VM stop, cold native VFS and
FUSE recovered both inode identities and the acknowledged bytes. Neither
cold reader changed the member. This comparison took 14 boots. The 88-boot
rename matrix covered vacant and occupied destinations, including a victim
with a surviving link, with inline and indexed manifests. The first
selector-write error fenced mutation, cold readers saw the predecessor,
and repair exposed only an intact prepared successor. The earlier receiver
had kernel diagnostics split the fence marker; the final run used the
separate serial channel for that marker and still required the exact
writable-descriptor and directory fence checks and the backing I/O error.
Only the QA fixture changed between those runs.

The installed CLI also tried `snapshot hold`, `release` and `holds` against
an unmounted child of a live FUSE Pool. All three refused without falling
back to direct member access. On a read-only mount of the child, listing
still returned one hold, but hold and release refused and the member hash
did not change. On a writable remount, release reduced only the child's
count to zero; after export, offline listing confirmed the child's zero
and the root's unchanged one.

| VM102 artifact | SHA-256 |
| --- | --- |
| Package checks (`exact-c53ee0998-stock.1ZZhH5`) | `72d404220de22851048640b683703dedcebb66ebfdca0e184e5a59b9fd3ec370` |
| QA bundle manifest | `f04097d5347d10ceba6b017bdfe6a467d63a5c310f7e360ff4ffd199e738409f` |
| Installed CLI | `b9053fb8426390d524464dad93a3a7b0d0d2791ebe827393fe8f4528aaa0a9e8` |
| Installed VFS module | `151c09e81c74392fb3734d018261f2f1b48ca6a8dd310edbf180abeff6d42cbb` |
| Receiver checks (`c53ee0998-installed-alias-serial.LiwY9h`) | `ee9bd5fc6d7350e4b08465f6a54f9473e5f6b30dec1db914466597827fdf2a01` |

Both receivers ran on the same QA host with a disposable signer. This is
not an independent rebuild, release signing, a physical power cut, or
performance acceptance.

## Installed native source-alias rename on `531c49c71`

On December 19, 2026, guest b851 packaged exact master revision
`531c49c712d64438e6f5304cbf973b288a4fcd85`, tree
`e5ee85bf748d2b300b7c3c972021987a162eab4d`. From the pinned inputs, the same
QA guest rebuilt the workspace and both modules and reused its verified
Linux `7.3.8` kernel. Two disconnected receivers each started with an
empty Nix store and verified the same 42-path closure. The first refused
an unsigned bundle and a QA-signed bundle for an unselected revision
before importing any path. The second verified the installed binaries
and then made its store read-only before exercising them.

With the installed Linux, CLI and VFS module, moving one of three hard
links preserved the inode and the ability to write through the descriptor
opened before the move. Cold native VFS and read-only FUSE recovered the
three names and the acknowledged overwrite after abrupt VM stops. The
same- and cross-directory cases ran 14 boots including ext4 controls.
The unmodified `--cross-rename-only` runner passed all 132 matrix boots.
In all four new selector-failure cases, directory sync and writes through
the held source were fenced; intact repair moved exactly one binding,
and damaged prepared metadata refused repair without changing the member.
See the [native comparison](../ordinary-native-vfs/README.md#move-one-source-hard-link-in-native-vfs)
for the original installed refusal and the module-only controls.

| Guest b851 evidence | SHA-256 |
| --- | --- |
| Exact source archive | `69a77e31a4e16ad38675f7cffa3139b05538d71bea091e18b5101072254e13a6` |
| QA bundle manifest (`exact-531c49c71-stock.DiYPDQ`) | `7a755bedf89df02b9e6e5a235f3b242bfc10bf6947a00e43523f5e2cd3187055` |
| Package and first install checks (same directory) | `a3c01273970b2398c390ceb7a2f1e7cd24586774739a4ef716a741d38b035786` |
| Second install and runtime checks (`531c49c71-installed-source-alias.qqTKdr`) | `aef85e32d77b3de0fe0ebf84229e52580d254106f730834c30d45c30c56c05a7` |

This is local QA with an ephemeral signer. It does not test physical
power loss, matched performance, an independently rebuilt closure, or
a release signature.

### Installed native append on `2280cfd4a`

On December 19, 2026, b851 packaged exact master revision
`2280cfd4ace5d264c3e9c51b08006984555715fd`, tree
`6fd85a4b9369d8dfc97aae142b4a69b264b75cfb`. Two disconnected receivers
verified the same 42-path closure from empty Nix stores. The first
refused unsigned and wrong-revision bundles before import. The second
verified the installed runtime and remounted its store read-only. Its
native module matched the module in the [original append comparison](../ordinary-native-vfs/README.md#native-append-chooses-eof-across-hard-links)
byte for byte.

The 14 live and cold boots (including ext4 controls) exercised
concurrent appends through hard links, open-time and `F_SETFL` append,
positional flags, and a short write at the file-size limit. After abrupt
VM stops, native VFS and read-only FUSE found the exact bytes under both
aliases. The unmodified `--sync-growth-only` runner passed all 22 boots.
Its linked arm checked the exact 128 KiB accepted prefix, a selector I/O
error without advancing the description, predecessor readback, and
intact repair with the expected bytes and timestamps.

| Guest b851 evidence | SHA-256 |
| --- | --- |
| Exact source archive | `957d9c93caea267bdf01ca76ce76599c381f0d3795afde29fe19c40d15f66279` |
| QA bundle manifest (`exact-2280cfd4a-stock.AFEmKF`) | `00e521480b39d98802c72016c9793c641e5e82c7ada3cab034083090b19d3e35` |
| Package and first install checks (same directory) | `49ba353194f141cd7ed3669f0d00733f445189bc6015f849847acee4f69cd408` |
| Second install and runtime checks (`2280cfd4a-installed-append.Rt0QX8`) | `89d24299fb517387f3c44d78c3646c0ba412ff062f8df39e6fd3a02f6055753e` |

This used an ephemeral QA signer, a same-guest rebuild of the workspace
and modules, and the unchanged pinned Linux `7.3.8` kernel. It is not an
independent rebuild, release signature, or performance result.

### Installed native vacant directory moves on `03c27721c`

On December 19, 2026, b851 packaged exact master revision
`03c27721c5e31385e70465ce182dd3927e0bcecc`, tree
`81afecb0ba5b9d7996f4bfdd0df7a620701e67c1`. The QA guest rebuilt the
workspace and both modules from pinned inputs and reused its verified
Linux `7.3.8` kernel. Two disconnected receivers each started with an
empty Nix store and verified the same 42-path closure. The first refused
an unsigned bundle and a signed bundle for the unselected revision before
import. The second checked the installed binaries, including a byte-for-byte
match of the [VFS module used in the original comparison](../ordinary-native-vfs/README.md#move-a-directory-to-a-vacant-name),
and ran the tests from its read-only store.

All 44 directory-move boots and 132 regular-file rename boots passed.
The directory matrix checked moves to vacant names in the same or a
new parent, with inline and indexed directories. It covered a held
directory's identity and `..`, parent link counts, and cold native and
read-only FUSE readback. Following a selector I/O failure, the old view
remained readable on cold open. Repair refused a damaged prepared
directory header without changing the member; intact repair installed
the exact move.

| Guest b851 evidence | SHA-256 |
| --- | --- |
| Exact source archive | `6d86cb0871d892d2e3e940e80b47cba32b12e32ba919c6b4f6ce49e999523b24` |
| QA bundle manifest (`exact-03c27721c-stock.NOByfi`) | `d346010bcea5f5035b79248923a5519251fc91ac87e9f5e70dd69bcf26232979` |
| Package and first install checks (same directory) | `8befcf1178eff9e379a185ff387785cbb5d310e8c564bc9d2ed4e764f66d1714` |
| Second install and runtime checks (`03c27721c-installed-directory-move.IfsX3K`) | `07fa5a0e743cbf6de2ac3095fa2844564b7f5413cae2979a22d8c5eeb426cb09` |

This is same-guest QA with an ephemeral signer and abrupt VM stops. It
is not an independent rebuild, release signing, electrical power-cut
evidence, or performance acceptance. Native directory replacement and
exchange are outside the tested scope.

### Installed native directory replacement on `802936265`

On December 19, 2026, VM102 rebuilt the workspace and both modules from
`802936265fd8a97bf8c41c04ae3691704a7dd301`, tree
`df5d94ce3807a31ac728028f0b7135711400a171`, using the pinned inputs and
verified Linux `7.3.8` kernel. An empty disconnected Nix store refused an
unsigned bundle and a signed bundle for the unselected revision before
import. Two empty stores independently imported the same 42-path closure
on VM102. The second mounted its store read-only and tested the installed
CLI, kernel and module without substitution. The installed VFS module
matched the [tested candidate](../ordinary-native-vfs/README.md#replace-an-empty-directory-in-native-vfs)
byte for byte.

All 241 boots passed: 44 same-parent and cross-parent empty-directory
replacements, 44 vacant-directory moves, 132 regular-file rename and
hard-link cases, and 21 focused `rmdir` boots for the shared empty-directory
check. After the first normal selector write failed, the live mount fenced
and cold admission read the predecessor. Repair refused damaged prepared
metadata without altering the member; on the intact image it sealed the exact
replacement, which cold native VFS and read-only FUSE both observed.

| VM102 evidence | SHA-256 |
| --- | --- |
| Exact source archive | `3523225d908a9ad7d8e1c9d226278078c7f45dee4ef4b341491458ee267c9fd6` |
| QA bundle manifest (`exact-802936265-stock.a4tUpr`) | `35fb0d0640826a088568fbf3453a21a2e2691c60ec1bd432ac3083faf073a3bd` |
| Package and first install checks (same directory) | `6cb87ce5beef37d0b68a604348ed80bae4833027e6f00f55b80f00c27604a14f` |
| Second install and runtime checks (`802936265-installed-directory-replacement.sp7usJ`) | `71508ff3ff88937edf990c1d58c0a9f1adb393d57cc9a76135e8f5849958dbad` |

This is same-guest QA with an ephemeral signer and abrupt VM stops. It
is not independent rebuild, release signing, electrical power-cut evidence,
exchange coverage, or native performance acceptance.

### Installed native exchange on `d66fc1213`

On December 19, 2026, VM102 rebuilt the workspace and both modules from
`d66fc12134799d131efae0326a1b6428bd25adb6`, tree
`47d0a4ae70f67180be5cce17220db7abd400a9a8`, against pinned inputs and the
verified Linux `7.3.8` kernel. A disconnected empty Nix store refused an
unsigned bundle and a signed bundle for the unselected revision before
import. Two empty stores independently imported the same 42-path closure
on VM102. The second mounted its store read-only and used the installed
CLI, kernel and module without substitution. The VFS module's SHA-256
matched the earlier test-only module; the installed CLI was rebuilt from
this revision.

The repository's `--exchange-only` runner passed all 176 boots: inline and
indexed directories, both parent relationships, and four type pairings.
Tests checked held descriptors, directory ancestry and link counts,
acknowledged and interrupted selector writes, a read-only predecessor,
refusal of damaged prepared state without member writes, and exact repair
of the intact prepare. Cold native VFS and read-only FUSE agreed on the
exchanged names, identities and contents after acknowledgment and repair.

| VM102 evidence | SHA-256 |
| --- | --- |
| Exact source archive | `dd7c42b8e59d848c5da40e663186283a69da5a64c48c55fd4b8079bd2aa90dd9` |
| QA bundle manifest (`exact-d66fc1213-stock.casNNX`) | `9b4f1bdd9566d847e2937d8b286517d4eed787917a8e79f3b7307b8811fbfd1d` |
| Package and first install checks (same directory) | `5e921b3a90a881d8549711eedc7469557836d776ea4fdc82f536c1af935190bf` |
| Second install and exchange checks (`d66fc1213-installed-exchange-retest.2WnusS`) | `abc9cb999b9d7bf0e4e473e9f989e40f0db15d632bf8336428e96274ef8d2b96` |

The subsequent exact-package regression run passed all 44 directory
replacement and 44 vacant directory-move boots. It did **not** pass the
full suite: live indexed cross-directory file replacement with 20 seed
entries faulted at the task stack boundary. The failed run and its console
are retained in `d66fc1213-installed-exchange-retest.2WnusS`, ledger
`c7cc814fcc7e8f57a65c3385ea1398ae4c2235e6bf0cec4b87f645b21aee7900`.
The exchange-only result above remains valid; this revision does not
qualify the native rename suite.

The stack-reduction candidate retained the same kernel and CLI and used a
test-only native module. Its 495-boot trial passed all exchange, directory
replacement and move, regular-file rename, explicit-times and rmdir cases,
including 66 boots repeating the faulting indexed replacement and its cut
recovery. A second 76-boot trial passed indexed alias removal with pending
write checkpoints. Both cold readers saw the same committed view.

| VM102 candidate evidence | SHA-256 |
| --- | --- |
| Offline candidate build (`native-rename-stack-build.ki3jCm`) | `c38582d06341f67f1f7f68b75106ef3e8e13975923b28fa852fbdd3e78649b28` |
| Mounted regression (`native-rename-stack-mounted.ae90FE`) | `fe67182bfe51cf09ed3f989670cc3aa27e231bdee93e8888d335d244db81c126` |
| Indexed alias checkpoints (`native-rename-stack-linked.xb1cc9`) | `cfa13e6cdb7593dd155688ac817cf871ed5978dcaa4cfa60a0c6cd1dd4d09019` |
| Namespace checker (`native-rename-stack-proof-bound.Y69Bim`) | `257434b904cf294b2596da92d10cdc24b264e74461b9c9691844336d68f5cd10` |

This is same-guest QA with an ephemeral signer and abrupt VM stops. It
is not independent rebuild, release signing, electrical power-cut evidence,
FUSE-origin exchange, or native performance acceptance.

### Installed native rename stack correction on `24b0c6360`

On December 19, 2026, VM102 built and rebuilt the offline package from
`24b0c6360dfe30e6b20d34e9815c4cb0f691e348` (tree
`b734ada27bdaa1bf1b28156258c55b38ca742bdb`) with pinned Linux 7.3.8.
Unsigned and wrong-revision imports failed. The QA-signed closure installed
42 paths into an empty disconnected store. The installed native module
matched the earlier candidate byte for byte. The mounted runner installed
that same closure into a second empty store, made the store read-only, and
used the installed CLI, kernel and modules without replacement binaries.

All 571 boots passed: 66 repetitions of the 11-boot indexed regular-file
replacement case, 132 cross-parent regular-file rename boots, 176 exchange
boots, 44 directory replacement and 44 vacant-directory move boots, 12
explicit-times boots, 21 rmdir boots and 76 indexed alias removal boots.
Both alias cases exercised acknowledged ranges, prepared checkpoint cuts,
fencing, recovery and slot reuse. The cold native VFS and read-only FUSE
readers agreed on the selected state. This closes the exact-package stack
regression recorded above; it does not qualify performance, electrical
power loss, or independent release provenance.

| VM102 retained evidence | SHA-256 |
| --- | --- |
| Source archive | `1a6786c784a1f70e090a2e99763a82d945affe1be4622e3dd84b7f19afccb189` |
| Installed native VFS module | `860d7b57934f037a2dba3456bfd08c06735c64e20e15450faa56545968fb2a30` |
| QA bundle manifest | `8406ba83cb0a1b225d0393d64885e91fea5145877f53d8835977b1707431c881` |
| Package and receiver checks (`exact-24b0c6360-stock.d50WdG`) | `c097751df540ae796c0a25d3c46e458bc451c55ec30fadf091eebc9840e1c78c` |
| Mounted checks (`24b0c6360-installed-rename-stack.1WC3wr`) | `dcd49562fa95416ade62ea14dfb4f9990ef402a534f418687303e44876f7821f` |

### Installed native zero-length truncation on `c456a3132`

On December 20, 2026, VM102 built and rebuilt
`c456a3132d5aaaa8eca589c14bbdb2c6a1d10de2` (tree
`f985380744a3634f110c4a76df900b86dc15b0e0`) offline against pinned Linux
7.3.8. The QA-signed closure installed into an empty disconnected store;
unsigned and wrong-revision imports failed. The packaged native VFS module
matched the tested module byte for byte. A second fresh install used the
archive's runner and installed CLI, kernel and module without substitution.
All 143 boots passed: 37 zero-length truncation, 12 explicit timestamps,
22 sync-growth, 10 full-sync and 62 overwrite-fault boots. The exact
source check audited 278 closed theorems and matched the generated
namespace expressions.

| VM102 retained evidence | SHA-256 |
| --- | --- |
| Package (`exact-c456a3132-stock.xlo4Fp`) | `7af58f0cede7c8a97ac5c5cfeee343fbf153161990ab6ef6e85d3efb2c12ba75` |
| QA bundle manifest | `ab1e221553c8968ed8d67f27856f772bc4468083bf111a2b2199ca1a1b212803` |
| Installed VFS module | `6529d692f73937351af183e448d14c61dbc723cd945ad953555514d07b6bf188` |
| Mounted checks (`c456a3132-installed-native-truncate.m9JDLw`) | `4533e6740be12a6ba1640a01c3d51a7411abbf1e1aba4f7ccc3e45c4511a1e94` |
| Exact source proof (`c456a3132-native-resize-proof.3HnhYl`, sealed checks) | `6ead45dd3e524db8d241d2228691022806155fcb0270bc3ba52ca5d3ab545364` |

This confirms the [clean native zero-length path](../ordinary-native-vfs/README.md#zero-length-native-truncation),
not nonzero shrink, sparse extension, resize over pending ranges, power
loss, performance or independent release provenance.

### Installed native nonzero shrink on `5d9184b16`

On December 20, 2026, VM102 built and rebuilt
`5d9184b1699efeac113c69de7625d516aea09e85` (tree
`dbf62643c926b761ed148faddde1f0f2115a8996`) offline against pinned Linux
7.3.8. The 42-path QA closure installed into an empty disconnected store;
unsigned and wrong-revision imports failed. The packaged native VFS module
matched the tested module byte for byte. A separate fresh store ran the
archived regression driver with the installed runtime and no substitutions.
All 166 boots passed: 23 nonzero shrink, 37 zero truncate, 12 explicit
timestamps, 22 append growth, 10 full sync, and 62 overwrite faults.
The exact source check audited 280 closed theorems and matched the generated
namespace expressions.

| VM102 retained evidence | SHA-256 |
| --- | --- |
| Package (`exact-5d9184b16-stock.fZSBuq`) | `5c52355166f89b2fd91489a7e947f69dfcb1fb8f1bbc09893afd2baf9a3950de` |
| QA bundle manifest | `4d3ee725ca9da8964349943c7be42c7fb44f4fc3ee344a223472a6e89b8ef2ae` |
| Installed VFS module | `ed59c1af5480d3f03409e258fa7497cc0cd67f3bda4cd29800da1fef9f808625` |
| Mounted checks (`5d9184b16-installed-native-shrink.IqL84L`) | `d2b97481c260a075ce6da19d4c6fe4ba393024a98bdd63a69ddb86003e4bcc9a` |
| Exact source proof (`5d9184b16-native-shrink-proof.7XYvnT`) | `f8173b0394b577a5185af39c9f8a508dc2489abcd0494ab05469aae7e6fe215b` |

This confirms [clean dense native shrink](../ordinary-native-vfs/README.md#nonzero-native-shrink),
including first-selector recovery and FUSE readback. It does not qualify
sparse extension, resize over pending ranges, power loss, performance,
or independent release provenance.

### Installed native sparse extension on `d6cc9c28e`

On December 20, 2026, VM102 built and rebuilt
`d6cc9c28ed441d81418b3b98eef7c8566aa92b91` (tree
`c6a7b17d97a4400d177bbecc12b9d79c168b3246`) offline against pinned Linux
7.3.8. The 42-path QA closure installed into an empty disconnected store;
unsigned and wrong-revision imports failed. The packaged native VFS module
matched the tested module byte for byte. A separate fresh store ran the
archived regression driver with the installed runtime and no substitutions.
All 202 boots passed: 36 extension, 23 nonzero shrink, 37 zero truncate,
12 explicit timestamps, 22 append growth, 10 full sync, and 62 overwrite
faults. The exact source check audited 282 closed theorems and matched
the generated namespace expressions.

| VM102 retained evidence | SHA-256 |
| --- | --- |
| Package (`exact-d6cc9c28e-stock.RVIO9f`) | `2e5b635a075b8a086fa9c7d43d2b621461c2bbf4be6edfd174ec9d7b52cecf8b` |
| QA bundle manifest | `004c514b7ba6a1f6247dc36b85afaf04cf4848baca377690a636580ea7817e77` |
| Installed VFS module | `c88da8dbda63eb7f93bcb6aa7686825ff20e513c01ce636276dc7c4620cb9643` |
| Mounted checks (`d6cc9c28e-installed-native-extension-retry.zNfLHG`) | `d95ef0c3c8a32f56e25ac85bbc07df5c9a43e1297b610b4e8dfde2b862afe167` |
| Exact source proof (`d6cc9c28e-native-extension-proof.46mw51`) | `6d41e96af49f5c7df7c190d106b9f8ec49af77df5b1459cc907d8f0305e911f6` |

The first mounted wrapper (`d6cc9c28e-installed-native-extension.Atuv6x`)
installed and verified the package but omitted the comparison checksum
file and stopped before the first boot. The retry included that file;
it used the same package and did not substitute a module.

This confirms [native sparse extension from a clean dense predecessor](../ordinary-native-vfs/README.md#sparse-native-extension),
including first-selector recovery and FUSE readback. It does not qualify
later sparse writes or resizes, physical power loss, performance, or
independent release provenance.

### Installed first native sparse write on `7ae7a29a1`

On December 20, 2026, VM102 built and rebuilt
`7ae7a29a11a3450e310c1d9f74805e7eba6d4a8a` (tree
`b3bed4992bf720664038c2e8dadbfd60b5a98d0e`) offline against pinned Linux
7.3.8. The 42-path QA closure installed into an empty disconnected store;
unsigned and wrong-revision imports failed. The packaged native VFS module
matched the tested module byte for byte. All 229 boots used the installed
runtime without substitutions: 27 first sparse write, 36 extension, 23
nonzero shrink, 37 zero truncate, 12 timestamps, 22 append growth, 10 full
sync, and 62 overwrite faults. The exact source audit checked 285 closed
theorems and matched the generated namespace expressions.

The matched pinned `generic/014` rerun used two fresh 2 GiB members with
ext4 and the installed native filesystem. Ext4 passed the unmodified
upstream row. TideFS completed the sparse write probe and the separate
seed `74185`'s 512-byte `write` at 9,811,781; it then returned
`EOPNOTSUPP` on `ftruncate(4,908,378)`. Ext4 completed both calls. Both
arms synced and unmounted cleanly. The TideFS row is still a failure.
The match confirms the next behavior to fix, not a row timing.

| VM102 retained evidence | SHA-256 |
| --- | --- |
| Package (`exact-7ae7a29a1-stock.f4v3Lz`) | `a2cccfd6579eacad951dec44399cd779bdc6792c4a654b62c26ed11fe1290cb6` |
| QA bundle manifest | `bdf1f0d1b533df7093ba0468b24c22542d4ef8504dc77b83e71af0d5738fbb09` |
| Installed VFS module | `bdfc0c84d5d5957471364e10fe4570a649ad11d5de4f779447e6aa90e3294052` |
| Mounted checks (`7ae7a29a1-installed-native-sparse-first.xLGD6g`) | `5f183e260f2af45bb1ddbed24227104a3cc5329765494973e631983b25530262` |
| Pinned `generic/014` (`7ae7a29a1-installed-generic014.t2dqvE`) | `27648e732362a839b45312d66a9a63dddc76063f2df88b8c72d520e18a47b66a` |
| Exact source proof (`7ae7a29a1-exact-proof.zf2aDP`) | `a70d910ee7e9cdc61635932eff4095b18455bc850b73db6efd81f08109d99534` |

This confirms the [first sparse write of a clean empty native file](../ordinary-native-vfs/README.md#first-sparse-write-candidate),
including first-selector recovery and FUSE readback. It does not qualify
later sparse writes or resizes, physical power loss, performance, or
independent release provenance.

### Installed native sparse resize on `cd2bde38f`

On December 20, 2026, VM102 built and rebuilt
`cd2bde38f39f6890d7f9bbe6298b194d7b404854` (tree
`cf6f7d1d51b8ea98eb55df3d2c78c7e4b0caf691`) offline against pinned Linux
7.3.8. The 42-path QA bundle installed into an empty disconnected store.
The packaged VFS module matched the tested resize module byte for byte.
All 256 mounted checks used the installed runtime without substitutions:
27 sparse resize, 27 first sparse write, 36 extension, 23 nonzero shrink,
37 zero truncate, 12 timestamps, 22 append growth, 10 full sync, and 62
overwrite faults. The exact source audit checked 289 closed theorems and
matched the generated namespace expressions.

With pinned xfstests `63a29724a85f1999e49bf0a9bf0d22643b6116e5` and fresh
2 GiB members, ext4 passed upstream `generic/014`; installed native TideFS
failed it. The separate seed `74185` completed its write and truncate on
both carriers. In the 10,000-iteration replay with seed `1797735143`, ext4
completed the run. TideFS wrote 512 bytes at offset 245,400,011 and cut
the file to 166,321,601 bytes, leaving a hole with no data rows. The next
512-byte write at offset 53,220,604 returned `EOPNOTSUPP`. Both carriers
synced and unmounted cleanly. The failed TideFS row yields no timing claim.

| VM102 retained evidence | SHA-256 |
| --- | --- |
| Package (`exact-cd2bde38f-stock.J0hr9t`) | `5df3ef9611032ecaeae8fb6b740b27120c8719994181c5ca8e4d6001ac46ead0` |
| QA bundle manifest | `d353f7ccb9702454f1395d20ddeaf2aeb65cff50daaeea869512e7e9669df43c` |
| Installed VFS module | `d581414e5221015491cb9ee0a5f23e1db396436be0d5570c99932b64f1648382` |
| Mounted checks (`cd2bde38f-installed-native-sparse-resize.0wqjxG`) | `895cb67fc516f23fe423676b1ba86555eed70a57c21b8c558d379d2d6bc84763` |
| Pinned `generic/014` (`cd2bde38f-installed-generic014.ZoHNGx`) | `82d5f4a94f21507a101d530b8052643ff1f1631bfd6875a1cc8c525e82194787` |
| Exact source proof (`cd2bde38f-exact-proof.jn9wap`) | `826825cf309eaa4fa4861cb6e0373b86bb3784eaecbca6665895bf575b25a027` |

This confirms the [selected sparse resize](../ordinary-native-vfs/README.md#resize-a-selected-native-sparse-file),
including native recovery and FUSE readback. The QA signer and same-VM
rebuild do not establish independent release provenance or qualification
under physical power loss.
