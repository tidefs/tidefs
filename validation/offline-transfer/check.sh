#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run inside private mount and network namespaces on a disposable Linux host.
set -euo pipefail
export LC_ALL=C
if [ "$#" -ne 5 ]; then
    echo "usage: $0 SOURCE NEW_SCRATCH EVIDENCE STATIC_BUSYBOX EXACT_REVISION" >&2
    exit 2
fi
src=$1 scratch=$2 evidence=$3 busybox=$4 revision=$5
[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || exit 2
here=$(dirname -- "$(readlink -f -- "$0")")
umask 077
if [ "$(readlink /proc/self/ns/mnt)" = "$(readlink /proc/1/ns/mnt)" ] ||
   [ "$(readlink /proc/self/ns/net)" = "$(readlink /proc/1/ns/net)" ]; then
    echo 'refusing to obscure a live system store or use the host network' >&2
    exit 2
fi
if [ "$(awk -F: 'NR > 2 {gsub(/[[:space:]]/, "", $1); print $1}' /proc/net/dev)" != lo ]; then
    echo 'network namespace is not empty' >&2
    exit 2
fi
export NIX_REMOTE=local
nx() {
    nix --extra-experimental-features 'nix-command flakes' --option substituters '' "$@"
}
mapfile -t roots < <(awk '{print $2}' "$evidence/output-paths.txt")
[ "${#roots[@]}" = 4 ]
[ "$(awk '{printf "%s ",$1}' "$evidence/output-paths.txt")" = 'default tidefsPosixVfsKmod tidefsBlockKmod linuxKernelStable ' ]
for p in "${roots[@]}"; do [[ "$p" =~ ^/nix/store/[a-z0-9]{32}-[^/[:space:]]+$ ]] && [ -d "$p" ]; done
mkdir "$scratch/receiver" "$scratch/transfer-cases"
manifest() {
    nx path-info --offline --recursive --json "${roots[@]}" | python3 -c '
import json, sys
rows = json.load(sys.stdin)
print(json.dumps(sorted((r["path"], r["narHash"], r["narSize"], sorted(r["references"]))
                        for r in rows), indent=2))'
}
manifest > "$evidence/producer-closure.json"
mapfile -t closure < <(nix-store --query --requisites "${roots[@]}" | sort -u)
[ "${#closure[@]}" -ge "${#roots[@]}" ]
incoming="$scratch/incoming"
policy="$scratch/trust"
keys=$(mktemp -d "$scratch/test-signers.XXXXXX")
mkdir "$incoming" "$policy"
for k in signer wrong; do ssh-keygen -q -t ed25519 -N '' -f "$keys/$k"; done
# Enroll a public key independently of the transferred files. Never import
# incoming keys into this policy. Destroy both disposable signing keys before
# starting the receiver. Save only public policy and signed metadata.
{ printf 'tidefs-release namespaces="tidefs-offline-v1" '; cat "$keys/signer.pub"; } > "$policy/signers"
cp "$evidence/output-paths.txt" "$incoming/output-paths.txt"
cp "$evidence/producer-closure.json" "$incoming/closure.json"
bundle="$incoming/transfer.nix-export.zst"
nix-store --export "${closure[@]}" | zstd -q -T1 -3 -o "$bundle"
sha256sum < "$bundle" > "$evidence/transfer.sha256"
wc -c < "$bundle" > "$evidence/transfer.bytes"
bash "$here/manifest.sh" "$incoming" "$revision" > "$incoming/manifest"
cp "$incoming/manifest" "$keys/wrong-manifest"
ssh-keygen -Y sign -f "$keys/signer" -n tidefs-offline-v1 "$incoming/manifest"
ssh-keygen -Y sign -f "$keys/wrong" -n tidefs-offline-v1 "$keys/wrong-manifest"
mv "$keys/wrong-manifest.sig" "$policy/wrong.sig"
rm -- "$keys/"{signer,signer.pub,wrong,wrong.pub,wrong-manifest}
rmdir "$keys"
cp "$policy/signers" "$incoming/manifest" "$incoming/manifest.sig" "$evidence/"
# Overmount the build store with an empty directory for the receiver. Its
# database, state, and profile cannot see the previous registrations.
bound=0
cleanup() { if [ "$bound" = 1 ]; then umount /nix; fi; }
trap cleanup EXIT
mount --bind "$scratch/receiver" /nix
bound=1
mkdir -p /nix/store /nix/var/nix
[ -z "$(ls -A /nix/store)" ]
for p in "${roots[@]}"; do [ ! -e "$p" ]; done
auth() {
    local received=$1 stage=$2 expected=$3
    bash "$here/authenticate.sh" "$received" "$stage" "$policy/signers" "$expected" >&2 || return
    zstd -qdc "$stage/transfer.nix-export.zst" | nix-store --import
}
reject() {
    local case=$1 path=$2 expected=$3 diagnostic=$4
    if auth "$path" "$scratch/rejected-$case" "$expected" > "$evidence/reject-$case.log" 2>&1; then
        echo "unexpected import: $case" >&2
        return 1
    fi
    grep -Eq "$diagnostic" "$evidence/reject-$case.log"
    [ -z "$(ls -A /nix/store)" ]
    [ ! -e "$scratch/receiver-profile" ]
    printf 'refused %s before import\n' "$case"
}
mkdir "$scratch/unsigned" "$scratch/wrong-key" "$scratch/changed-bytes" \
      "$scratch/changed-roots" "$scratch/changed-closure"
cp "$incoming/manifest" "$scratch/unsigned/"
cp "$incoming/manifest" "$scratch/wrong-key/"
cp "$policy/wrong.sig" "$scratch/wrong-key/manifest.sig"
cp "$incoming/"{manifest,manifest.sig,closure.json,output-paths.txt} "$scratch/changed-bytes/"
printf 'not the signed archive\n' > "$scratch/changed-bytes/transfer.nix-export.zst"
for field in roots closure; do
    copy="$scratch/changed-$field"
    cp "$incoming/"{manifest,manifest.sig,closure.json,output-paths.txt} "$copy/"
    ln "$incoming/transfer.nix-export.zst" "$copy/transfer.nix-export.zst"
    case $field in
        roots) printf '\n' >> "$copy/output-paths.txt";;
        closure) printf '\n' >> "$copy/closure.json";;
    esac
done
other=0000000000000000000000000000000000000000
[ "$other" != "$revision" ] || other=1111111111111111111111111111111111111111
reject unsigned "$scratch/unsigned" "$revision" 'manifest.sig.*No such file'
reject wrong-key "$scratch/wrong-key" "$revision" 'Could not verify signature|No principal matched'
reject wrong-revision "$incoming" "$other" 'does not match the selected revision'
reject changed-archive "$scratch/changed-bytes" "$revision" 'does not match the received bytes'
reject changed-roots "$scratch/changed-roots" "$revision" 'does not match the received bytes'
reject changed-closure "$scratch/changed-closure" "$revision" 'does not match the received bytes'
auth "$incoming" "$scratch/authenticated" "$revision" > "$evidence/imported-paths.txt" \
    2> "$evidence/signature-verification.log"
# The receiver uses its authenticated copy of the metadata. The producer's
# copy is used only as a control for the same-host gate.
cmp "$scratch/authenticated/output-paths.txt" "$evidence/output-paths.txt"
mapfile -t roots < <(awk '{print $2}' "$scratch/authenticated/output-paths.txt")
sort -u "$evidence/imported-paths.txt" > "$scratch/import-set"
printf '%s\n' "${closure[@]}" | cmp - "$scratch/import-set"
manifest > "$evidence/receiver-closure.json"
cmp "$scratch/authenticated/closure.json" "$evidence/receiver-closure.json"
# Check the registered paths against their actual NAR bytes. The detached
# distribution signature was checked before the local import above.
nx store verify --offline --recursive --no-trust "${roots[@]}"
profile="$scratch/receiver-profile"
nx profile install --offline --profile "$profile" "${roots[@]}"
nx profile list --offline --profile "$profile" --json > "$evidence/receiver-profile.json"
cli=$(readlink -f "$profile/bin/tidefsctl")
worker=$(readlink -f "$profile/bin/tidefs-virtiofs-worker")
kernel="${roots[3]}/bzImage"
release=$(python3 -IB "$here/kernel-release.py" "$kernel")
module_dir="lib/modules/$release/extra"
vfs=$(readlink -e "$profile/$module_dir/tidefs_posix_vfs.ko")
block=$(readlink -e "$profile/$module_dir/tidefs_block_kmod.ko")
[ "$cli" = "${roots[0]}/bin/tidefsctl" ]
[ "$worker" = "${roots[0]}/bin/tidefs-virtiofs-worker" ]
[ "$vfs" = "${roots[1]}/$module_dir/tidefs_posix_vfs.ko" ]
[ "$block" = "${roots[2]}/$module_dir/tidefs_block_kmod.ko" ]
[ -x "$cli" ] && [ -x "$worker" ] && [ -s "$vfs" ] && [ -s "$block" ] && [ -s "$kernel" ]
for module in "$vfs" "$block"; do
    vermagic=$(modinfo -F vermagic "$module")
    if [ "${vermagic%% *}" != "$release" ]; then
        printf '%s: vermagic does not match boot image release %s\n' "$module" "$release" >&2
        exit 1
    fi
done
printf 'verified kernel and native module release: %s\n' "$release"
"$cli" --version
sha256sum "$cli" "$worker" "$vfs" "$block" "$kernel" "$busybox" > "$evidence/receiver-runtime.sha256"
printf 'verified closure paths: %s\n' "${#closure[@]}"
cd "$src"
base="$scratch/transfer-cases"
mkdir "$evidence/gates"
for name in m2 fuse-native block-native; do
    case "$name" in
        m2) args=(validation/power-cut/run.py "$cli" "$kernel" "$busybox" builtin "$base/$name");;
        fuse-native) args=(validation/fuse-to-native/run.py "$cli" "$kernel" "$busybox" "$vfs"
                          "$base/$name" --accel kvm --neighbor-ublk builtin --descriptor-cut backup);;
        block-native) args=(validation/ublk-to-native/run.py "$cli" "$kernel" "$busybox" "$block"
                           builtin "$base/$name" --accel kvm --profile native-height-mixed-pending-cut);;
    esac
    rc=0
    python3 -E -s -B -u "${args[@]}" 2>&1 | tee "$evidence/gates/$name.log" || rc=$?
    printf '%s\n' "$rc" > "$evidence/gates/$name.result"
    if [ -d "$base/$name" ]; then
        mkdir "$evidence/gates/$name"
        find "$base/$name" -maxdepth 1 -type f \( -name '*.console' -o -name '*sha256*.txt' \) \
             -exec cp -t "$evidence/gates/$name" -- {} +
    fi
    [ "$rc" = 0 ]
done
