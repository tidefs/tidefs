#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
if [[ $# -lt 2 || $# -gt 3 || $EUID != 0 ]]; then
    echo "usage (root on a disposable Linux QA guest): $0 TIDEFSCTL SCRATCH_PARENT [write|barrier|tail|complete-cut|torn-cut|hold-close|hold-error|hold-sync|hold-preseal|hold-order-{first,second,all,error,group,data,seal-error,group-error}|hold-{create,stamp}[-cut|-error]|hold-rename|hold-rename-cut|hold-rename-selected-error|hold-rename-selected-cut|hold-mixed|sync-cut|mirror-{hold,write,before-sync,after-sync,tail}-{first,second}|mirror-half-cut|mirror-fsync-{handoff,create}[-error|-cut]]" >&2
    exit 2
fi
# Keep the instrumented service private, including on an aborted run.
# Parent namespace and other users' I/O must never see its socket.
if [[ ${TIDEFS_CLOSE_MNT_NS:-} != "$(readlink /proc/self/ns/mnt)" ]]; then
    exec unshare --mount --propagation private bash -c '
        export TIDEFS_CLOSE_MNT_NS=$(readlink /proc/self/ns/mnt)
        exec bash "$@"' bash "$0" "$@"
fi
stage=${3:-write}
fault_stage=$stage
mirror_leg=
sync_end=
rename_selected=
case $stage in
    write) injected=S8_INJECTED_PWRITE64 ;;
    barrier) injected=S8_INJECTED_MEMBER_BARRIER ;;
    tail) injected=S8_INJECTED_POST_SYNC_STOP ;;
    complete-cut|torn-cut) injected=S8_INJECTED_CLOSE_CUT ;;
    hold-close|hold-sync|hold-mixed|sync-cut) injected= ;;
    hold-order-first|hold-order-second|hold-order-all|hold-order-group|hold-order-data|\
    hold-preseal|hold-rename|hold-rename-cut|hold-create|hold-create-cut|hold-stamp|hold-stamp-cut)
        injected=; fault_stage=hold-sync ;;
    hold-batch-file|hold-batch-directory|hold-batch-sync|hold-batch-cut|hold-batch-pressure|hold-batch-bitmap)
        injected=; fault_stage=hold-sync ;;
    hold-order-error|hold-order-group-error|hold-batch-error|hold-create-error|hold-stamp-error) injected=S8_INJECTED_MEMBER_BARRIER; fault_stage=hold-sync-error ;;
    hold-rename-selected-error|hold-rename-selected-cut)
        injected=; fault_stage=${stage#hold-}; rename_selected=$fault_stage ;;
    hold-error|hold-order-seal-error) injected=S8_INJECTED_MEMBER_BARRIER; fault_stage=hold-error ;;
    mirror-hold-first|mirror-hold-second|mirror-write-first|mirror-write-second|mirror-before-sync-first|mirror-before-sync-second|mirror-after-sync-first|mirror-after-sync-second|mirror-tail-first|mirror-tail-second)
        injected=
        case $stage in *-first) mirror_leg=0 ;; *-second) mirror_leg=1 ;; esac
        fault_stage=${stage#mirror-}
        fault_stage=${fault_stage%-*}
        case $fault_stage in hold) fault_stage=hold-close ;; before-sync) fault_stage=barrier ;; esac ;;
    mirror-half-cut) injected=; mirror_leg=1; fault_stage=half-cut ;;
    mirror-fsync-handoff|mirror-fsync-handoff-error|mirror-fsync-handoff-cut|\
    mirror-fsync-create|mirror-fsync-create-error|mirror-fsync-create-cut)
        injected=; mirror_leg=1
        case $stage in *-error) sync_end=error ;; *-cut) sync_end=cut ;; *) sync_end=ok ;; esac ;;
    *) echo "unknown member failure stage: $stage" >&2; exit 2 ;;
esac
umask 077
ctl=$(realpath -- "$1"); test -x "$ctl"
src=$(cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d -- "$(realpath -- "$2")/close-member.XXXXXXXX")
mountpoint="$work/mnt"
member="$work/member.img"
members=("$member")
create_layout=()
if [[ -n "$mirror_leg" ]]; then
    members+=("$work/member2.img")
    create_layout=(--redundancy replicated=2)
fi
images=("${members[@]}")
loops=()
case ${TIDEFS_TEST_MIRROR_LOOP:-0} in
    0) media=(--file-devices) ;;
    1) [[ -n "$mirror_leg" ]] || { echo 'loop mode requires a mirror case' >&2; exit 2; }
       media=() ;;
    *) exit 2 ;;
esac
pool="close-member-${work##*.}"
worker=
service=
# Retention checks lock paths relative to /run with RESOLVE_NO_XDEV.
# Mount the whole private anchor, not just its child, for the normal case.
# Also exercise a refused retention policy without editing the host policy.
mkdir -- "$mountpoint" "$work/runtime"
test ! -L /run
case ${TIDEFS_TEST_NO_RETENTION:-0} in
    0) anchor=/run; mkdir -- "$work/runtime/tidefs" ;;
    1) anchor=/run/tidefs; test ! -L "$anchor"; mkdir -p -- "$anchor" ;;
    *) exit 2 ;;
esac
runtime_target=$anchor; anchor=
printf 'evidence: %s\n' "$work"
ismounted(){
    [[ $(findmnt -rn -M "$mountpoint" -o SOURCE,FSTYPE) == 'tidefs fuse' ]]
}
finish(){
    rc=$?; trap - EXIT
    touch "$work/release"
    touch "$work/rename-selected-release"
    if [[ -n "$worker" ]]; then
        kill -KILL "$worker" 2>/dev/null || true
        wait "$worker" || true
    fi
    if [[ -n "$service" ]]; then
        kill -TERM "$service" 2>/dev/null || true
        wait "$service" || true
    fi
    if ismounted; then umount -- "$mountpoint" || rc=1; fi
    # Cold import can start its own clean provider. Its 15s idle exit
    # releases the last lock in this private runtime. Never detach a busy
    # anchor or signal an untracked process.
    for _ in {1..200}; do
        [[ -n "$anchor" ]] || break
        if umount -- "$anchor" 2>"$work/umount.log"; then anchor=; break; fi
        sleep .1
    done
    if [[ -n "$anchor" ]]; then cat "$work/umount.log" >&2; rc=1; fi
    # A test never takes a caller-supplied device. Detach only the original
    # mappings after both owners have released the private runtime.
    for i in "${!loops[@]}"; do
        if [[ -z "$anchor" ]] && ! ismounted &&
            found=$(losetup -j "${images[i]}" | cut -d: -f1) && [[ $found == "${loops[i]}" ]] &&
            mounts=$(lsblk -nr -o MOUNTPOINTS "${loops[i]}") && [[ -z "$mounts" ]]; then
            losetup -d "${loops[i]}" || rc=1
        else
            echo "refusing to detach unconfirmed mapping ${loops[i]}" >&2; rc=1
        fi
    done
    if (( rc == 0 )); then rm -- "${images[@]}"; fi
    exit "$rc"
}
trap finish EXIT
fault_source=fail.c
if [[ -n "$sync_end" ]]; then fault_source=sync-fault.c; fi
"${CC:-cc}" -std=c17 -Wall -Wextra -Werror -fPIC -shared -pthread -o "$work/fail.so" "$src/$fault_source" -ldl
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
test "${#TIDEFS_ROOT_AUTHENTICATION_KEY_HEX}" -eq 64
mount_tidefs(){
    local phase=$1
    shift
    if [[ $phase == cleanup ]]; then
        local prior
        prior=$(od -An -N8 -j282624 -tu8 -- "$member" | tr -d ' ')
        env LD_PRELOAD="$work/fail.so" S8_FAULT_STAGE=cleanup S8_FAULT_MEMBER="$member" S8_CLEANUP_PRIOR="$prior" \
            S8_ARRIVED="$work/cleanup-synced" S8_RELEASE="$work/cleanup-release" \
            "$ctl" pool import "$pool" --foreground --mountpoint "$mountpoint" "$@" --devices "${members[@]}" >"$work/$phase.log" 2>&1 &
    elif [[ $phase == fault && -n "$sync_end" ]]; then
        # Reject a final fsync on the owner; inject only on the provider.
        env LD_PRELOAD="$work/fail.so" S8_SYNC_ROLE=owner S8_WORK="$work" S8_SYNC_END="$sync_end" \
            S8_FAULT_MEMBER="$member" S8_MIRROR_MEMBER="${members[1]}" \
            "$ctl" pool import "$pool" --foreground --mountpoint "$mountpoint" "$@" --devices "${members[@]}" >"$work/$phase.log" 2>&1 &
    else
        "$ctl" pool import "$pool" --foreground --mountpoint "$mountpoint" "$@" --devices "${members[@]}" >"$work/$phase.log" 2>&1 &
    fi
    worker=$!
    if [[ $phase == cleanup ]]; then
        for _ in {1..300}; do
            if [[ -f $work/cleanup-synced ]]; then break; fi
            kill -0 "$worker"
            sleep .05
        done
        test -f "$work/cleanup-synced"
        held observe-cleanup
    fi
    for _ in {1..300}; do
        if ismounted; then break; fi
        kill -0 "$worker"
        sleep .1
    done
    ismounted
    test "$(readlink -- "/proc/$worker/exe")" = "$ctl"
}
sha256sum "$ctl"
if [[ -n "$rename_selected" ]]; then
    command -v b3sum >/dev/null
    export S8_ARRIVED="$work/arrived" S8_RELEASE="$work/release"
    export S8_RENAME_ARM="$work/rename.arm" S8_RENAME_SELECTION_ARRIVED="$work/rename-selected-arrived"
    export S8_RENAME_SELECTION_RELEASE="$work/rename-selected-release"
    unset S8_MIRROR_MEMBER S8_MIRROR_TARGET
fi
truncate -s 256M -- "${images[@]}"
if (( ${#media[@]} == 0 )); then
    for image in "${images[@]}"; do
        device=$(losetup --find --show "$image")
        loops+=("$device")
        [[ -b "$device" && $(blockdev --getsize64 "$device") == 268435456 ]]
    done
    # Wait for the udev probe locks before isolating /run.
    udevadm settle --timeout=10
    members=("${loops[@]}"); member=${members[0]}
    printf 'loop members: %s %s\n' "${members[@]}"
fi
mount --bind "$work/runtime" "$runtime_target"
anchor=$runtime_target
timeout 60 "$ctl" pool create --no-mount "$pool" "${media[@]}" "${create_layout[@]}" --devices "${members[@]}" >"$work/create.log"
# Production startup clears its environment. Start the real peer explicitly
# in this namespace; passing LD_PRELOAD through an owner would hide fallback.
(
    export LD_PRELOAD="$work/fail.so" S8_FAULT_MEMBER="$member" S8_FAULT_STAGE="$fault_stage"
    unset S8_MIRROR_MEMBER S8_MIRROR_TARGET
    if [[ -n "$mirror_leg" ]]; then
        export S8_MIRROR_MEMBER="${members[1]}" S8_MIRROR_TARGET="$mirror_leg"
    fi
    export S8_ARRIVED="$work/arrived" S8_RELEASE="$work/release"
    if [[ -n "$sync_end" ]]; then
        export S8_SYNC_ROLE=provider S8_WORK="$work" S8_SYNC_END="$sync_end"
    fi
    exec -a tidefs-io "$ctl"
) >"$work/service.log" 2>&1 &
service=$!
for _ in {1..100}; do
    if [[ -S /run/tidefs/host-io/register ]]; then break; fi
    kill -0 "$service"
    sleep .05
done
test -S /run/tidefs/host-io/register
export_owner(){
    timeout -k 5 30 "$ctl" pool export "$pool"
    wait "$worker"; worker=; ! ismounted
}
held(){
    timeout -k 5 35 python3 -I "$src/held.py" "$stage" "$1" "$mountpoint" "$worker" "$pool" "$ctl" "$service" "$work"
}
mirror(){
    timeout -k 5 35 python3 -I "$src/mirror.py" "$stage" "$1" "$mountpoint" "$worker" "$pool" "$ctl" "$service" "$work"
}
mirror_fsync(){
    timeout -k 5 35 python3 -I "$src/mirror-fsync.py" "$stage" "$1" "$mountpoint" "$worker" "$pool" "$ctl" "$service" "$work"
}
case "$stage" in
    hold-*|sync-cut)
        mount_tidefs seed
        held seed
        export_owner ;;
    mirror-fsync-*)
        mount_tidefs seed
        mirror_fsync seed
        export_owner ;;
    mirror-*)
        mount_tidefs seed
        mirror seed
        export_owner ;;
esac
mount_tidefs fault
case "$stage" in
    hold-*|sync-cut) held write ;;
    mirror-fsync-*) mirror_fsync write ;;
    mirror-*) mirror write ;;
    *) timeout -k 5 35 python3 -I "$src/client.py" "$stage" write "$mountpoint" "$worker" "$work" "$ctl" "$pool" "$service" ;;
esac
rc=0; wait "$worker" || rc=$?; worker=
test "$rc" = 137
touch "$work/release"
if [[ -n $injected ]]; then
    test "$(grep -c '^S8_INJECTED_' "$work/service.log")" = 1
    grep "^$injected " "$work/service.log"
fi
if [[ $stage == tail ]]; then grep -x S8_OBSERVED_POST_SYNC_RANGE "$work/service.log"; fi
umount -- "$mountpoint"; ! ismounted
# Let the original service consume its outstanding custody and close the
# claim before cold recovery. Do not mount through a replacement provider.
for _ in {1..250}; do
    if ! kill -0 "$service" 2>/dev/null; then break; fi
    sleep .1
done
! kill -0 "$service" 2>/dev/null || exit 1
wait "$service"; service=
case "$stage" in
    hold-rename-selected-error|hold-rename-selected-cut)
        mount_tidefs reopen --read-only
        grep -qw ro < <(findmnt -rn -M "$mountpoint" -o OPTIONS)
        held verify
        export_owner
        mount_tidefs cleanup
        grep -qw rw < <(findmnt -rn -M "$mountpoint" -o OPTIONS)
        held cleanup
        export_owner
        mount_tidefs final --read-only
        held final
        export_owner ;;
    hold-*|sync-cut)
        mount_tidefs reopen --read-only
        held verify
        export_owner ;;
    mirror-fsync-*)
        mount_tidefs reopen --read-only
        grep -qw ro < <(findmnt -rn -M "$mountpoint" -o OPTIONS)
        mirror_fsync verify
        export_owner ;;
    mirror-*)
        mount_tidefs reopen --read-only
        grep -qw ro < <(findmnt -rn -M "$mountpoint" -o OPTIONS)
        mirror verify
        export_owner ;;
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
