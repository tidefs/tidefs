#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
export LC_ALL=C
if [[ $# -lt 2 || $# -gt 3 || $EUID != 0 ]]; then
    echo "usage (root on a disposable Linux QA guest): $0 TIDEFSCTL SCRATCH [fixed|reference]" >&2
    exit 2
fi
ctl=$(realpath -- "$1"); [[ -x $ctl ]]
scratch=$(realpath -- "$2"); [[ -d $scratch ]]
mode=${3:-fixed}
[[ $mode = fixed || $mode = reference ]]
src=$(cd -- "$(dirname -- "$0")" && pwd)
checker=$(realpath -- "$src/../../scripts/tidefs-source-tree-check.py"); [[ -f $checker ]]
umask 077
d=$(mktemp -d -- "$scratch/held-dir.XXXXXXXX")
printf 'evidence: %s\n' "$d"
mkdir -- "$d/mnt" "$d/ext4"
[[ $(findmnt -rn -T "$d/ext4" -o FSTYPE) = ext4 ]]
timeout 15 python3 -IB "$src/client.py" ext4 "$d/ext4" "$d/ext4.json"
unshare --mount --propagation private /bin/bash -se -- "$d" "$ctl" "$checker" "$src/client.py" "$mode" <<'MOUNT'
set -euo pipefail
d=$1; ctl=$2; checker=$3; client=$4; mode=$5
mount=$d/mnt; member=$d/member.img; pool=held-dir-${d##*.}; owner=
ismounted() { [[ $(findmnt -rn -M "$mount" -o SOURCE,FSTYPE) = 'tidefs fuse' ]]; }
cleanup() {
    local rc=$?
    trap - EXIT
    if [[ -n $owner ]]; then kill -KILL "$owner" 2>/dev/null || :; wait "$owner" || :; fi
    if ismounted; then umount -- "$mount" || rc=1; fi
    if (( rc == 0 )); then rm -- "$member"; fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
start() {
    "$ctl" pool import "$pool" --foreground --mountpoint "$mount" --devices "$member" >"$d/$1.log" 2>&1 & owner=$!
    for _ in {1..300}; do
        kill -0 "$owner"
        if ismounted; then return; fi
        sleep .1
    done
    return 1
}
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(python3 -IB -c 'import secrets; print(secrets.token_hex(32))')
truncate -s 256M -- "$member"
timeout -k 5 45 "$ctl" pool create --no-mount "$pool" --file-devices --devices "$member" >"$d/create.log"
start write-owner
timeout -k 5 35 python3 -IB "$client" "$mode" "$mount" "$d/tide.json" "$owner" "$ctl" "$member" "$checker"
rc=0; wait "$owner" || rc=$?; owner=; [[ $rc = 137 ]]
umount -- "$mount"
start reopen-owner
timeout -k 5 35 python3 -IB "$client" verify "$mount" "$d/tide.json"
timeout -k 5 30 "$ctl" pool export "$pool"
wait "$owner"; owner=
[[ -z $(findmnt -rn -M "$mount") ]]
MOUNT
[[ ! -e $d/member.img ]]
printf 'MOUNTED_HELD_DIRECTORY_SYNC_PASS=%s\n' "$mode"
