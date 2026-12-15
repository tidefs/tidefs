#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
export LC_ALL=C NIX_REMOTE=local
if [ "$#" -ne 4 ]; then
    echo "usage: $0 INCOMING NEW_INSTALL_DIR TRUSTED_SIGNERS EXPECTED_REVISION" >&2
    exit 2
fi
incoming=$1 install_dir=$2 signers=$3 revision=$4
[[ "$install_dir" = /* && "$revision" =~ ^[0-9a-f]{40}$ ]] || exit 2
here=$(dirname -- "$(readlink -f -- "$0")")
fail() { printf '%s\n' "$*" >&2; exit 1; }
nx() { nix --extra-experimental-features 'nix-command flakes' --option substituters '' "$@"; }
umask 077
mkdir -- "$install_dir"
# This directory is ours. Its parent and trust policy must be controlled by
# the receiver. Keep the candidate's Nix GC root at its original path.
trap '[ -L "$install_dir/profile" ] || rm -rf -- "$install_dir"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
stage="$install_dir/.stage"
bash "$here/authenticate.sh" "$incoming" "$stage" "$signers" "$revision" >&2

outputs=(default tidefsPosixVfsKmod tidefsBlockKmod linuxKernelStable)
mapfile -t records < "$stage/output-paths.txt"
[ "${#records[@]}" = "${#outputs[@]}" ] || fail 'signed output list must name all four outputs'
roots=()
for i in "${!outputs[@]}"; do
    [[ "${records[i]}" =~ ^"${outputs[i]}"\ (/nix/store/[0123456789abcdfghijklmnpqrsvwxyz]{32}-[a-zA-Z0-9+._?=-]+)$ ]] ||
        fail "signed output list has an invalid ${outputs[i]} row"
    path=${BASH_REMATCH[1]}
    for root in "${roots[@]}"; do [ "$root" != "$path" ] || fail 'signed outputs must be distinct'; done
    roots+=("$path")
done
zstd -qdc -- "$stage/transfer.nix-export.zst" | nix-store --import > "$stage/imported-paths.txt"
sort -u "$stage/imported-paths.txt" > "$install_dir/imported-paths.txt"
nix-store --query --requisites "${roots[@]}" | sort -u > "$stage/registered-paths.txt"
cmp -- "$install_dir/imported-paths.txt" "$stage/registered-paths.txt" ||
    fail 'imported paths do not match the closure of the signed roots'
bash "$here/closure.sh" "${roots[@]}" > "$install_dir/closure.json"
cmp -- "$stage/closure.json" "$install_dir/closure.json" ||
    fail 'registered closure does not match signed metadata'
# Authentication comes from the detached bundle signature. This check compares
# each registered NAR hash with the bytes in the local store.
nx store verify --offline --recursive --no-trust "${roots[@]}"

kernel="${roots[3]}/bzImage"
release=$(python3 -IB "$here/kernel-release.py" "$kernel")
module_dir="lib/modules/$release/extra"
candidate="$install_dir/.nix-profile"
nx profile install --offline --profile "$candidate" "${roots[@]}"
for program in tidefsctl tidefs-virtiofs-worker tidefs-card-owner tidefs-sume-pci-preflight; do
    path=$(readlink -e -- "$candidate/bin/$program") || fail "missing $program in the profile"
    [ "$path" = "${roots[0]}/bin/$program" ] && [ -x "$path" ] || fail "incorrect installed $program"
done
launcher=$(readlink -e -- "$candidate/bin/tidefs-sume-launch") || fail 'missing SUME launcher in the profile'
[ "$launcher" = "${roots[0]}/libexec/tidefs-sume/sume_launch.py" ] && [ -x "$launcher" ] ||
    fail 'incorrect installed SUME launcher'
[ "$(readlink -e -- "$candidate/bzImage")" = "$kernel" ] || fail 'incorrect installed boot image'
modules=(tidefs_posix_vfs.ko tidefs_block_kmod.ko)
for i in "${!modules[@]}"; do
    relative="$module_dir/${modules[i]}"
    path=$(readlink -e -- "$candidate/$relative") || fail "missing $relative in the profile"
    [ "$path" = "${roots[i+1]}/$relative" ] && [ -s "$path" ] || fail "incorrect installed $relative"
    vermagic=$(modinfo -F vermagic "$path")
    [ "${vermagic%% *}" = "$release" ] || fail "$path: vermagic does not match boot image release $release"
done
"$candidate/bin/tidefsctl" --version
printf 'verified kernel and native module release: %s\n' "$release"
cp -- "$stage/output-paths.txt" "$install_dir/output-paths.txt"
printf '%s\n' "$revision" > "$install_dir/revision"
rm -r -- "$stage"
ln -sT -- .nix-profile "$install_dir/profile"
