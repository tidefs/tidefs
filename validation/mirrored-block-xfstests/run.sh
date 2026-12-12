#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
[[ $# == 2 && ($2 == pilot || $2 == timed) ]]
root=$(realpath -e -- "$1"); mode=$2
[[ $root =~ ^/dev/shm/tfs-timed-block-[a-zA-Z0-9._-]+$ && $(id -u) == 0 ]]
[[ $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
base=$(cd -- "$(dirname -- "$0")/../.." && pwd -P)
xfs=$root/xfstests; cli=$root/bin/tidefsctl
[[ -x $cli && -x $xfs/check && -x $xfs/src/godown ]]
# The upstream dm-flakey test uses a fixed mapping name. Only run this on a
# dedicated QA guest, not on a shared host or alongside another storage test.
exec {lock}>/run/lock/tidefs-mirrored-block-xfstests.lock
flock -n "$lock"
for cmd in mkfs.ext4 sfdisk losetup zpool zfs xfs_io dmsetup modprobe udevadm; do command -v "$cmd"; done
[[ ! -e /dev/mapper/flakey-test ]]
if dmsetup info flakey-test >/dev/null 2>&1; then exit 1; fi
modprobe dm-flakey; modprobe ublk_drv; modprobe zfs
[[ -c /dev/ublk-control && -c /dev/zfs ]]; dmsetup targets | grep -q '^flakey '
if pgrep -x rustc || pgrep -x cargo || pgrep -x qemu-system-x86; then exit 1; fi
(( $(df --output=avail -B1 "$root" | tail -1) > 3*1024*1024*1024 ))
sha256sum "$cli" "$xfs/check" "$xfs/tests/generic/"{047,047.out,057,057.out}
uname -a; mke2fs -V; zfs version

run_case() (
    kind=$1 row=$2 trial=$3
    umask 077
    case_dir=$(mktemp -d "$root/$mode-$trial-$kind-${row##*/}.XXXXXXXX")
    pool="xfr${case_dir##*.}"
    test_mnt=$case_dir/test; scratch_mnt=$case_dir/scratch
    mkdir "$test_mnt" "$scratch_mnt" "$case_dir/tmp"
    owner= disk=; loops=(); images=(); members=()
    attach_loop() {
        local dev
        images+=("$1"); dev=$(losetup --find --show "${@:2}" "$1"); loops+=("$dev")
    }
    cleanup() {
        rc=$?; trap - EXIT; set +e
        owned_flakey=0
        if [[ -b ${disk:-/nonexistent} && -e /dev/mapper/flakey-test ]]; then
            # A failed check may leave its own flakey mapping; never remove a
            # mapping unless the selected scratch device is its exact slave.
            mapping=$(readlink -f /dev/mapper/flakey-test)
            if [[ -e /sys/class/block/${mapping##*/}/slaves/${disk##*/} ]]; then
                dmsetup resume flakey-test || rc=1; owned_flakey=1
            else rc=1; fi
        fi
        for mnt in "$scratch_mnt" "$test_mnt"; do
            if mountpoint -q "$mnt"; then timeout --kill-after=5 60 umount -- "$mnt" || rc=1; fi
        done
        if ((owned_flakey)); then timeout --kill-after=5 60 dmsetup remove flakey-test || rc=1; fi
        if [[ -n $owner ]]; then
            kill -TERM "$owner" 2>/dev/null || :
            for i in {1..300}; do kill -0 "$owner" 2>/dev/null || break; sleep .1; done
            if kill -0 "$owner" 2>/dev/null; then
                rc=1; kill -KILL "$owner" 2>/dev/null || :; wait "$owner" || :
            else wait "$owner" || rc=1; fi
            if [[ -n $disk && -b $disk ]]; then rc=1; fi
            if [[ ${#members[@]} == 2 ]]; then
                "$cli" pool scan --devices "${members[@]}" > "$case_dir/labels.log" &&
                    grep -q "pool_state=EXPORTED" "$case_dir/labels.log" || rc=1
            fi
        elif [[ $kind == zvol ]] && zpool list -H -o name "$pool" >/dev/null 2>&1; then
            timeout 90 zpool export "$pool" || rc=1
        fi
        for i in "${!loops[@]}"; do
            if [[ $(losetup -j "${images[i]}" | cut -d: -f1) == "${loops[i]}" ]] &&
               ! lsblk -nr -o MOUNTPOINT "${loops[i]}" | grep -q '[^ ]' &&
               [[ -z $(ls -A "/sys/class/block/${loops[i]##*/}/holders") ]] &&
               [[ ! -e /sys/class/block/${loops[i]##*/}p1/holders ||
                  -z $(ls -A "/sys/class/block/${loops[i]##*/}p1/holders") ]]; then
                losetup -d "${loops[i]}" || rc=1
            else rc=1; fi
        done
        for image in "${images[@]}"; do
            if [[ -z $(losetup -j "$image") ]]; then rm -- "$image" || rc=1; else rc=1; fi
        done
        [[ ! -e /dev/mapper/flakey-test ]] || rc=1
        printf 'CASE_EXIT %s %s %s %s\n' "$trial" "$kind" "$row" "$rc"
        exit "$rc"
    }
    trap cleanup EXIT; trap 'exit 143' TERM
    fallocate -l 256M "$case_dir/test.raw"
    attach_loop "$case_dir/test.raw"
    test_dev=${loops[0]}
    for i in a b; do
        image=$case_dir/$i.raw
        fallocate -l 1026M "$image"
        printf 'label: gpt\nunit: sectors\n\nstart=2048, size=2097152\n' | sfdisk --quiet "$image"
        attach_loop "$image" --partscan
        member=${loops[-1]}p1
        udevadm settle --timeout=10
        [[ $(blockdev --getsize64 "$member") == 1073741824 ]]
        members+=("$member")
    done
    if [[ $kind == ublk ]]; then
        # Fresh per-case key for this throwaway pool, not logged or persisted.
        export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX
        TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(od -An -v -N32 -tx1 /dev/urandom | tr -d ' \n')
        "$cli" pool create "$pool" --no-mount --redundancy replicated=2 --devices "${members[@]}"
        "$cli" volume create "$pool/data" --size 268435456 --devices "${members[@]}"
        "$cli" block attach "$pool/data" --devices "${members[@]}" --queue-depth 8 > "$case_dir/owner.log" 2>&1 &
        owner=$!
        for i in {1..600}; do
            disk=$(sed -n 's|^tidefs ublk carrier: serving \(/dev/ublkb[0-9]*\)$|\1|p' "$case_dir/owner.log")
            [[ -b $disk ]] && break
            if ! kill -0 "$owner"; then cat "$case_dir/owner.log"; exit 1; fi
            sleep .05
        done
    else
        zpool create -m none -o cachefile=none -o ashift=12 "$pool" mirror "${members[@]}"
        zfs create -s -V 256M -b 4K -o compression=off -o dedup=off -o checksum=on -o sync=standard "$pool/data"
        zpool status -P "$pool"
        zfs get -Hp volsize,volblocksize,compression,dedup,checksum,sync "$pool/data"
        udevadm settle --timeout=10
        disk=$(readlink -e "/dev/zvol/$pool/data")
        [[ $disk =~ ^/dev/zd[0-9]+$ ]]
    fi
    [[ $(blockdev --getsize64 "$disk") == 268435456 ]]
    mkfs.ext4 -q -F -E nodiscard,lazy_itable_init=0,lazy_journal_init=0 "$test_dev"
    mount -t ext4 -o noatime "$test_dev" "$test_mnt"
    [[ $(findmnt -rn -M "$test_mnt" -o SOURCE,FSTYPE) == "$test_dev ext4" ]]
    cat > "$case_dir/config" <<CFG
FSTYP=ext4
TEST_DEV=$test_dev
TEST_DIR=$test_mnt
SCRATCH_DEV=$disk
SCRATCH_MNT=$scratch_mnt
MKFS_OPTIONS='-E nodiscard,lazy_itable_init=0,lazy_journal_init=0'
MOUNT_OPTIONS='-o noatime'
CFG
    export HOST_OPTIONS=$case_dir/config RESULT_BASE=$case_dir/results TMPDIR=$case_dir/tmp
    cd "$xfs"
    # Time the exact upstream attempt and an explicit exported-device fsync;
    # setup and teardown are excluded for both carriers.
    verdict=0
    python3 - "$case_dir" "$row" "$disk" "$trial" "$kind" <<'PY' || verdict=$?
import os, subprocess, sys, time
case, row, disk, trial, kind = sys.argv[1:]
with open(case + '/row.log', 'xb') as log:
    start = time.monotonic_ns()
    rc = subprocess.run(['timeout', '--kill-after=12', '600', './check', row],
                        stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT).returncode
    end = time.monotonic_ns()
if rc:
    sys.exit(rc)
if os.path.ismount(case + '/scratch'):
    subprocess.run(['timeout', '--kill-after=5', '60', 'umount', case + '/scratch'], check=True)
with open(disk, 'rb', buffering=0) as dev:
    os.fsync(dev.fileno())
print('TIMING_NS', trial, kind, row, end-start, time.monotonic_ns()-end)
PY
    cat "$case_dir/row.log"
    ((verdict == 0))
    awk -v row="$row" -f "$base/scripts/xfstests-single-pass.awk" "$RESULT_BASE/check.log"
    awk -v row="$row" '$1==row && $2 ~ /^[0-9]+$/ {ok=1} END {exit !(NR == 1 && ok)}' "$RESULT_BASE/check.time"
    printf 'ROW_PASS %s %s %s\n' "$trial" "$kind" "$row"
)
if [[ $mode == pilot ]]; then
    run_case zvol generic/057 1
    run_case ublk generic/057 1
    run_case zvol generic/047 1
    run_case ublk generic/047 1
else
    for trial in 1 2 3; do
        kinds=(zvol ublk); if ((trial == 2)); then kinds=(ublk zvol); fi
        for kind in "${kinds[@]}"; do
            for row in generic/047 generic/057; do run_case "$kind" "$row" "$trial"; done
        done
    done
fi
