#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
export LC_ALL=C
if [[ $# != 4 || ( $1 != ext4 && $1 != tidefs ) ]]; then
    echo 'Usage: run.sh {ext4|tidefs} INSTALLED_TIDEFSCTL XFSTESTS_PACKAGE PRIVATE_SCRATCH' >&2
    exit 2
fi
kind=$1; cli=$(realpath -e -- "$2"); xfs=$(realpath -e -- "$3"); scratch=$(realpath -e -- "$4")
base=$(cd -- "$(dirname -- "$0")/../.." && pwd -P)
runner=$xfs/bin/xfstests-check; lib=$xfs/lib/xfstests; companion=$lib/src/tidefs-check-companion
[[ $(id -u) == 0 && $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
[[ -x $cli && -x $runner && -x $companion && -c /dev/fuse ]]
# xfstests sources HOST_OPTIONS and uses TEST_DIR as a shell word.
[[ $scratch =~ ^/[a-zA-Z0-9._/-]+$ && -d $scratch && $scratch != "$base" && $scratch != "$base/"* ]]
# Nix rewrites the interpreter path; pin the unchanged row body and gold output.
[[ $(tail -n +2 "$lib/tests/generic/001" | sha256sum | cut -d' ' -f1) = 70825e2c4df59a69327cfb0f49f79e8701bac9d152427e6f2e00ad028d211353 ]]
[[ $(sha256sum "$lib/tests/generic/001.out" | cut -d' ' -f1) = 6847650dd6892ee4e3402d4502577e437d46c059d37818d45907b1a1db6d2c7a ]]
[[ $(grep -cE '^iter [1-5] chain \.\.\. check ' "$lib/tests/generic/001.out") = 5 ]]
(( $(df --output=avail -B1 "$scratch" | tail -1) > 5*1024*1024*1024 ))
mdadm=$(realpath -e -- "${MDADM:-$(command -v mdadm)}"); [[ -x $mdadm ]]
exec {lock}>/run/lock/tidefs-mirrored-generic001.lock; flock -n "$lock"
md=/dev/md127; md_sys=/sys/class/block/md127
[[ ! -e $md && ! -e $md_sys ]]; ! compgen -G '/sys/class/block/md[0-9]*' >/dev/null
umask 077; case_dir=$(mktemp -d "$scratch/$kind.XXXXXXXX"); cd "$case_dir"
printf '%s\n' "$case_dir"; exec >result.log 2>&1
printf 'BACKEND=%s\n' "$kind"; date -u; uname -a; uptime
sha256sum "$cli" "$runner" "$lib/tests/generic/001" "$lib/tests/generic/001.out" "$companion" "$base/scripts/xfstests-single-pass.awk"
"$mdadm" --version; mke2fs -V
if pgrep -x rustc || pgrep -x cargo || pgrep -x qemu-system-x86; then
    echo 'Refusing to time the row during another build or VM workload'; exit 1
fi
mkdir test runner-tmp
mnt=$case_dir/test; pool="xfs001${case_dir##*.}"; dev="tidefs-${case_dir##*.}"
fs=fuse; owner=; md_attempted=0; loops=(); images=()
known_mount() { [[ $(findmnt -rn -M "$mnt" -o SOURCE,FSTYPE) == "$dev $fs" ]]; }
owned_owner() {
    [[ -n $owner && $(readlink "/proc/$owner/exe" 2>/dev/null) == "$cli" &&
       $(tr '\000' '\n' <"/proc/$owner/cmdline" | sed -n '4p') == "$pool" ]]
}
owned_md() {
    [[ ${#loops[@]} == 2 && -L $md_sys/slaves/${loops[0]##*/} && -L $md_sys/slaves/${loops[1]##*/} &&
       $(printf '%s\n' "$md_sys"/slaves/* | wc -l) == 2 ]]
}
cleanup() {
    rc=$?; trap - EXIT; set +e
    if findmnt -rn -M "$mnt" >/dev/null; then
        if known_mount && { [[ $kind == tidefs ]] || owned_md; }; then
            timeout 45 umount -- "$mnt" || rc=1
        else echo 'Cleanup refused unknown mount'; rc=1; fi
    fi
    if [[ -n $owner ]] && kill -0 "$owner" 2>/dev/null; then
        if owned_owner; then
            kill -TERM "$owner"
            for i in {1..120}; do kill -0 "$owner" 2>/dev/null || break; sleep .1; done
            if kill -0 "$owner" 2>/dev/null && owned_owner; then kill -KILL "$owner"; fi
        else echo 'Cleanup refused unknown owner'; rc=1; fi
    fi
    if [[ -n $owner ]]; then wait "$owner" || :; fi
    if ((md_attempted)) && [[ -d $md_sys/md ]]; then
        if owned_md && ! findmnt -rn -M "$mnt" >/dev/null; then
            "$mdadm" --stop "$md" || rc=1; udevadm settle --timeout=10 || rc=1
        else echo 'Cleanup refused unknown or busy RAID'; rc=1; fi
    fi
    if [[ ! -d $md_sys/md ]] && ! findmnt -rn -M "$mnt" >/dev/null; then
        for i in "${!loops[@]}"; do
            l=${loops[i]}; f=${images[i]}
            if [[ $(losetup -j "$f" | cut -d: -f1) == "$l" ]] &&
               ! lsblk -nr -o MOUNTPOINT "$l" | grep -q '[^ ]'; then losetup -d "$l" || rc=1
            else rc=1; fi
        done
        for f in "${images[@]}"; do
            if [[ -z $(losetup -j "$f") ]]; then rm -- "$f" || rc=1; else rc=1; fi
        done
    fi
    printf 'CASE-EXIT=%s\n' "$rc"; exit "$rc"
}
trap cleanup EXIT; trap 'exit 143' TERM
for n in 0 1; do
    f=$case_dir/$n.img; images+=("$f"); fallocate -l 1G "$f"; l=$(losetup --find --show "$f"); loops+=("$l")
    [[ $(blockdev --getsize64 "$l") == 1073741824 && $(stat -c '%b' "$f") -ge 2097152 ]]
done
udevadm settle --timeout=10
printf 'MEMBERS %s %s\n' "${loops[@]}"
if [[ $kind == ext4 ]]; then
    fs=ext4; dev=$md; export MDADM_NO_UDEV=1
    modprobe raid1; md_attempted=1
    "$mdadm" --create "$md" --run --homehost=none --name="g001-${case_dir##*.}" --level=1 --raid-devices=2 --metadata=1.2 --bitmap=none "${loops[@]}"
    udevadm settle --timeout=10; owned_md
    timeout 180 "$mdadm" --wait "$md" || [[ $(cat "$md_sys/md/sync_action") == idle ]]
    [[ $(cat "$md_sys/md/sync_action") == idle && $(cat "$md_sys/md/degraded") == 0 ]]
    mkfs.ext4 -q -F -E nodiscard,lazy_itable_init=0,lazy_journal_init=0 "$md"
    mount -t ext4 -o noatime,dev "$md" "$mnt"
else
    # Test key for these newly created disposable members only.
    export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX; TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '41%.0s' {1..32})
    "$cli" pool create --no-mount "$pool" --devices "${loops[@]}" --redundancy replicated=2 --json >create.json
    "$cli" pool import "$pool" --foreground --exit-on-unmount --mountpoint "$mnt" --devices "${loops[@]}" --fs-name "$dev" --coherency writeback --writeback-cache --options noatime,dev,allow_other >mount.log 2>&1 & owner=$!
    for i in {1..400}; do
        if known_mount; then break; fi
        kill -0 "$owner" 2>/dev/null || { tail -50 mount.log; exit 1; }; sleep .1
    done
    owned_owner
fi
known_mount; findmnt -rn -M "$mnt" -o SOURCE,FSTYPE,OPTIONS,TARGET; sync -f "$mnt"
printf 'FSTYP=%s\nTEST_DEV=%s\nTEST_DIR=%s\n' "$fs" "$dev" "$mnt" >config
if [[ $kind == ext4 ]]; then printf '%s\n' 'TEST_FS_MOUNT_OPTS=-o\ noatime,dev' >>config; fi
export HOST_OPTIONS=$case_dir/config TMPDIR=$case_dir/runner-tmp TIDEFS_CAPTURE_COMPANION=1
# The xfstests runner may unmount its copy; the operator mount must stay live.
ns=$(readlink /proc/self/ns/mnt); start=$(date +%s%N)
timeout --kill-after=12 600 unshare --mount --propagation private /bin/bash -ec '
    [[ $(readlink /proc/self/ns/mnt) != "$1" ]]; shift
    findmnt -rn -M "$1" -o SOURCE,FSTYPE | grep -Fxq "$2"; shift 2
    exec "$@"
' bash "$ns" "$mnt" "$dev $fs" "$runner" generic/001 >row.log 2>&1 || { tail -60 row.log; exit 1; }
row_end=$(date +%s%N); known_mount; sync -f "$mnt"; drained=$(date +%s%N)
printf 'ROW_WALL_NS=%s\nFSDRAIN_NS=%s\n' "$((row_end-start))" "$((drained-row_end))"
awk -v row=generic/001 -f "$base/scripts/xfstests-single-pass.awk" results/check.log
awk '$1=="generic/001" && $2 ~ /^[0-9]+$/ {row++} END {exit !(NR == 1 && row == 1)}' results/check.time
"$companion" check results/generic/001.companion; cat results/check.log
known_mount; closing=$(date +%s%N)
if [[ $kind == tidefs ]]; then
    timeout 180 "$cli" pool export "$pool" --devices "${loops[@]}"
    wait "$owner"; owner=
else
    timeout 45 umount -- "$mnt"
fi
closed=$(date +%s%N); ! findmnt -rn -M "$mnt"
printf 'CLEAN_CLOSE_NS=%s\n' "$((closed-closing))"
echo MATCHED-MIRRORED-ROW-001-ADMITTED
