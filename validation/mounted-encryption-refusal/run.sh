#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run with a fresh private tmpfs mounted at /run/tidefs in a Linux FUSE guest.
set -euo pipefail
bin=$(realpath "${1:?supply a staged tidefsctl binary}")
scratch=$(realpath "${2:?supply a disposable scratch directory}")
if [[ $(readlink /proc/self/ns/mnt) == "$(readlink /proc/1/ns/mnt)" ]] ||
    [[ $(findmnt -rn -M /run/tidefs -o FSTYPE) != tmpfs ]] ||
    [[ -n $(find /run/tidefs -mindepth 1 -maxdepth 1 -print -quit) ]]; then
    echo 'Use a fresh private tmpfs at /run/tidefs' >&2
    exit 2
fi
umask 077
root=$(mktemp -d "$scratch/qacrypto.XXXXXXXX")
mnt=$root/mnt
owner=
cleanup() {
    if [[ -n $owner ]]; then kill "$owner" 2>/dev/null || true; wait "$owner" || true; fi
    if mountpoint -q "$mnt"; then umount --lazy --no-canonicalize "$mnt"; fi
    rm -rf -- "$root"
}
trap cleanup EXIT
mkdir "$mnt"
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX
TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '42%.0s' {1..32})

name=qaenc-${root##*.}
member=$root/encrypted.img
envelope=$root/key.envelope
truncate -s 128M "$member"
"$bin" pool create "$name" --file-devices --no-mount --devices "$member" \
    --feature-flags encryption --encryption-envelope "$envelope" > "$root/create.log"
original=$(sha256sum "$member")
for mode in write read-only; do
    flags=()
    if [[ $mode == read-only ]]; then flags+=(--read-only); fi
    for key in envelope no-envelope; do
        request=("${flags[@]}")
        if [[ $key == envelope ]]; then request+=(--encryption-envelope "$envelope"); fi
        status=0
        timeout 10 "$bin" pool import "$name" --foreground --mountpoint "$mnt" "${request[@]}" --devices "$member" \
            > "$root/refusal.log" 2>&1 || status=$?
        if [[ $status != 1 ]] || ! grep -Fq 'device-level encryption is not supported on mounted filesystems (TFR-006)' "$root/refusal.log"; then
            cat "$root/refusal.log" >&2
            exit 1
        fi
        [[ $(sha256sum "$member") == "$original" ]]
        if mountpoint -q "$mnt"; then exit 1; fi
        [[ -z $(find /run/tidefs/import -mindepth 1 -maxdepth 1 -type f -print -quit 2>/dev/null || true) ]]
        printf '%s %s: no mount, no import record, unchanged member\n' "$mode" "$key"
    done
done

# Positive control: normal admission still mounts an unencrypted member.
name=qaplain-${root##*.}
member=$root/plain.img
truncate -s 128M "$member"
"$bin" pool create "$name" --file-devices --no-mount --devices "$member" > "$root/plain-create.log"
"$bin" pool import "$name" --foreground --mountpoint "$mnt" --devices "$member" > "$root/plain-mount.log" 2>&1 &
owner=$!
for ((i = 0; i < 200; i++)); do
    kill -0 "$owner" || { cat "$root/plain-mount.log" >&2; exit 1; }
    if mountpoint -q "$mnt" && timeout 4 "$bin" pool status "$name" >/dev/null 2>&1; then break; fi
    sleep .05
done
mountpoint -q "$mnt" || { cat "$root/plain-mount.log" >&2; exit 1; }
printf 'plain FUSE control\n' > "$mnt/check"
[[ $(cat "$mnt/check") == 'plain FUSE control' ]]
timeout 20 "$bin" pool export "$name" > "$root/export.log"
wait "$owner"
owner=
if mountpoint -q "$mnt"; then exit 1; fi
printf '%s\n' 'unencrypted control mounted, served bytes, and exported'
