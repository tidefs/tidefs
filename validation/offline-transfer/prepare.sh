#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Build and export the installer's four roots. This script never signs.
set -euo pipefail
export LC_ALL=C
fail() { printf '%s\n' "$*" >&2; exit 1; }
if [ "$#" -ne 2 ] || ! [[ "$1" = /* && "$2" =~ ^[0-9a-f]{40}$ ]]; then
    echo "usage: $0 NEW_ABSOLUTE_BUNDLE_DIR EXPECTED_GIT_REVISION" >&2
    exit 2
fi
here=$(dirname -- "$(readlink -f -- "$0")")
cd -- "$(git rev-parse --show-toplevel)"
checkout=$(pwd -P)
revision=$2
[ "$(git rev-parse --verify HEAD)" = "$revision" ] || fail 'checkout does not match expected revision'
status=$(git status --porcelain --untracked-files=all)
[ -z "$status" ] || fail 'use a clean checkout to prepare an offline bundle'
bundle=$(realpath -m -- "$1")
case "$bundle" in
    "$checkout"|"$checkout"/*) fail 'bundle destination must be outside the checkout';;
esac
[ ! -e "$1" ] && [ ! -L "$1" ] && [ ! -e "$bundle" ] || fail 'bundle destination already exists'

umask 077
stage=$(mktemp -d -- "$(dirname -- "$bundle")/.tidefs-export.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -- "$stage/bundle" "$stage/roots"
source="git+file://$checkout?shallow=1&rev=$revision"
nx() { nix --extra-experimental-features 'nix-command flakes' "$@"; }
roots=()
for output in default tidefsPosixVfsKmod tidefsBlockKmod linuxKernelStable; do
    nx build -L --no-update-lock-file --out-link "$stage/roots/$output" \
        "$source#packages.x86_64-linux.$output"
    path=$(readlink -e -- "$stage/roots/$output")
    [[ "$path" = /nix/store/* ]] || fail "not in the canonical Nix store: $path"
    roots+=("$path")
    printf '%s %s\n' "$output" "$path" >> "$stage/bundle/output-paths.txt"
done
nx --option substituters '' store verify --offline --recursive --no-trust "${roots[@]}"
bash "$here/closure.sh" "${roots[@]}" > "$stage/bundle/closure.json"
nix-store --query --requisites -- "${roots[@]}" | sort -u > "$stage/closure.txt"
mapfile -t closure < "$stage/closure.txt"
[ "${#closure[@]}" -ge "${#roots[@]}" ] || fail 'incomplete closure'
nix-store --export "${closure[@]}" |
    zstd -q -T1 -3 -o "$stage/bundle/transfer.nix-export.zst"
zstd -tq -- "$stage/bundle/transfer.nix-export.zst"
bash "$here/manifest.sh" "$stage/bundle" "$revision" > "$stage/bundle/manifest"
mv -nT -- "$stage/bundle" "$bundle"
[ ! -e "$stage/bundle" ] || fail 'bundle destination appeared during preparation'
printf 'Prepared unsigned offline bundle for %s: %s\n' "$revision" "$bundle"
