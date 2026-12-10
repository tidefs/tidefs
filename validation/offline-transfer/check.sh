#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run inside private mount and network namespaces on a disposable Linux host.
set -euo pipefail
if [ "$#" -ne 4 ]; then
    echo "usage: $0 SOURCE NEW_SCRATCH EVIDENCE STATIC_BUSYBOX" >&2
    exit 2
fi
src=$1 scratch=$2 evidence=$3 busybox=$4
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
[ "$(awk '{printf "%s ",$1}' "$evidence/output-paths.txt")" = 'default tidefsPosixVfsKmod tidefsBlockKmod linuxKernel_7_0 ' ]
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
bundle="$scratch/transfer.nix-export.zst"
nix-store --export "${closure[@]}" | zstd -q -T1 -3 -o "$bundle"
sha256sum < "$bundle" > "$evidence/transfer.sha256"
wc -c < "$bundle" > "$evidence/transfer.bytes"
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
zstd -qdc "$bundle" | nix-store --import > "$evidence/imported-paths.txt"
sort -u "$evidence/imported-paths.txt" > "$scratch/import-set"
printf '%s\n' "${closure[@]}" | cmp - "$scratch/import-set"
manifest > "$evidence/receiver-closure.json"
cmp "$evidence/producer-closure.json" "$evidence/receiver-closure.json"
# This tests copy integrity after importing trusted local input, not a
# distribution signature from an independent release publisher.
nx store verify --offline --recursive --no-trust "${roots[@]}"
profile="$scratch/receiver-profile"
nx profile install --offline --profile "$profile" "${roots[@]}"
nx profile list --offline --profile "$profile" --json > "$evidence/receiver-profile.json"
cli=$(readlink -f "$profile/bin/tidefsctl")
worker=$(readlink -f "$profile/bin/tidefs-virtiofs-worker")
vfs=$(readlink -f "$profile/lib/modules/7.0.0/extra/tidefs_posix_vfs.ko")
block=$(readlink -f "$profile/lib/modules/7.0.0/extra/tidefs_block_kmod.ko")
kernel="${roots[3]}/bzImage"
[ "$cli" = "${roots[0]}/bin/tidefsctl" ]
[ "$worker" = "${roots[0]}/bin/tidefs-virtiofs-worker" ]
[ "$vfs" = "${roots[1]}/lib/modules/7.0.0/extra/tidefs_posix_vfs.ko" ]
[ "$block" = "${roots[2]}/lib/modules/7.0.0/extra/tidefs_block_kmod.ko" ]
[ -x "$cli" ] && [ -x "$worker" ] && [ -s "$vfs" ] && [ -s "$block" ] && [ -s "$kernel" ]
[ "$(modinfo -F vermagic "$vfs" | cut -d' ' -f1)" = 7.0.0 ]
[ "$(modinfo -F vermagic "$block" | cut -d' ' -f1)" = 7.0.0 ]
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
