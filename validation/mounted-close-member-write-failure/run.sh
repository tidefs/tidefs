#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
if [[ $# -lt 2 || $# -gt 3 || $EUID != 0 ]]; then
    echo "usage (root on a disposable Linux QA guest): $0 TIDEFSCTL SCRATCH_PARENT [write|barrier|tail|complete-cut|torn-cut]" >&2
    exit 2
fi
stage=${3:-write}
case $stage in
    write) injected=S8_INJECTED_PWRITE64 ;;
    barrier) injected=S8_INJECTED_MEMBER_BARRIER ;;
    tail) injected=S8_INJECTED_POST_SYNC_STOP ;;
    complete-cut|torn-cut) injected=S8_INJECTED_CLOSE_CUT ;;
    *) echo "unknown member failure stage: $stage" >&2; exit 2 ;;
esac
umask 077
ctl=$(realpath -- "$1"); test -x "$ctl"
src=$(cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d -- "$(realpath -- "$2")/close-member.XXXXXXXX")
mountpoint="$work/mnt"
member="$work/member.img"
pool="close-member-${work##*.}"
worker=
mkdir -- "$mountpoint"
printf 'evidence: %s\n' "$work"
ismounted(){
    [[ $(findmnt -rn -M "$mountpoint" -o SOURCE,FSTYPE) == 'tidefs fuse' ]]
}
finish(){
    rc=$?; trap - EXIT
    if [[ -n "$worker" ]]; then
        kill -KILL "$worker" 2>/dev/null || true
        wait "$worker" || true
    fi
    if ismounted; then umount -- "$mountpoint" || rc=1; fi
    if (( rc == 0 )); then rm -- "$member"; fi
    exit "$rc"
}
trap finish EXIT
"${CC:-cc}" -std=c17 -Wall -Wextra -Werror -fPIC -shared -o "$work/fail.so" "$src/fail.c" -ldl
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
test "${#TIDEFS_ROOT_AUTHENTICATION_KEY_HEX}" -eq 64
mount_tidefs(){
    local phase=$1
    shift
    if [[ $phase == fault ]]; then
        env LD_PRELOAD="$work/fail.so" S8_FAULT_MEMBER="$member" S8_FAULT_STAGE="$stage" \
            "$ctl" pool import "$pool" --foreground --mountpoint "$mountpoint" --devices "$member" >"$work/fault.log" 2>&1 &
    else
        "$ctl" pool import "$pool" --foreground --mountpoint "$mountpoint" "$@" --devices "$member" >"$work/$phase.log" 2>&1 &
    fi
    worker=$!
    for _ in {1..300}; do
        if ismounted; then break; fi
        kill -0 "$worker"
        sleep .1
    done
    ismounted
    test "$(readlink -- "/proc/$worker/exe")" = "$ctl"
}
sha256sum "$ctl"
truncate -s 256M -- "$member"
timeout 60 "$ctl" pool create --no-mount "$pool" --file-devices --devices "$member" >"$work/create.log"
mount_tidefs fault
timeout -k 5 30 python3 "$src/client.py" "$stage" write "$mountpoint" "$worker"
rc=0; wait "$worker" || rc=$?; worker=
test "$rc" = 137
test "$(grep -c '^S8_INJECTED_' "$work/fault.log")" = 1
grep "^$injected " "$work/fault.log"
if [[ $stage == tail ]]; then grep -x S8_OBSERVED_POST_SYNC_RANGE "$work/fault.log"; fi
umount -- "$mountpoint"; ! ismounted
export_owner(){
    timeout -k 5 30 "$ctl" pool export "$pool"
    wait "$worker"; worker=; ! ismounted
}
case "$stage" in
    complete-cut|torn-cut)
        mount_tidefs reopen --read-only
        grep -qw ro < <(findmnt -rn -M "$mountpoint" -o OPTIONS)
        timeout -k 5 30 python3 "$src/client.py" "$stage" verify "$mountpoint"
        export_owner
        mount_tidefs retry
        timeout -k 5 30 python3 "$src/client.py" "$stage" rewrite "$mountpoint" "$worker"
        rc=0; wait "$worker" || rc=$?; worker=
        test "$rc" = 137
        umount -- "$mountpoint"; ! ismounted
        mount_tidefs final --read-only
        timeout -k 5 30 python3 "$src/client.py" "$stage" verify-rewrite "$mountpoint"
        export_owner ;;
    *)
        mount_tidefs reopen
        timeout -k 5 30 python3 "$src/client.py" "$stage" verify "$mountpoint"
        export_owner ;;
esac
