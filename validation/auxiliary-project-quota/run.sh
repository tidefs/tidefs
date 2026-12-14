#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
umask 077
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case ${1-}:${2-}:${3-} in
    /*:/*:|/*:/*:race|/*:/*:hole-refill|/*:/*:hole-refill-control|/*:/*:growth-refusal|/*:/*:growth-refusal-new-root|/*:/*:growth-retry|/*:/*:growth-retry-stale|/*:/*:first-prefix|/*:/*:first-prefix-control|/*:/*:first-prefix-new-root|/*:/*:reuse|/*:/*:reuse-short|/*:/*:reuse-boundary|/*:/*:removed-pack|/*:/*:selective-pressure|/*:/*:selective-pressure-s3|/*:/*:reuse-damaged|/*:/*:full|/*:/*:link-space|/*:/*:mirror-capacity|/*:/*:mirror-growth|/*:/*:mirror-quota-retry|/*:/*:retire-sync|/*:/*:custody-limit|/*:/*:custody-control|/*:/*:node-custody|/*:/*:node-custody-loss|/*:/*:node-custody-policy|/*:/*:node-quota-loss|/*:/*:detach-missing|/*:/*:detach-refused|/*:/*:live-refusal-detach|/*:/*:unlink-refusal-detach|/*:/*:retire-header|/*:/*:retire-header-refusal|/*:/*:retire-header-s3|/*:/*:link-sync|/*:/*:link-sync-s3|/*:/*:link-readback-s3|/*:/*:shared-project|/*:/*:shared-inodes|/*:/*:shared-contract|/*:/*:layered|/*:/*:quota-identity|/*:/*:hard-limits|/*:/*:live-hard-limits|/*:/*:hard-inode-limits|/*:/*:quota-owner|/*:/*:live-quota-owner|/*:/*:receipt-quota-owner|/*:/*:receipt-quota-limit|/*:/*:receipt-quota-charge|/*:/*:install-pack-charge|/*:/*:retire-quota-owner|/*:/*:retire-quota-charge|/*:/*:unmarked-quota-owner|/*:/*:legacy-quota-owner|/*:/*:stage-quota-identity|/*:/*:payload-fault|/*:/*:wrong-inode-read|/*:/*:busy-directory|/*:/*:anonymous-stage|/*:/*:anonymous-write-eio|/*:/*:anonymous-sync-eio|/*:/*:anonymous-sync-eio-control|/*:/*:readonly-tier|/*:/*:readonly-tier-s3|/*:/*:wait-interrupt|/*:/*:wait-interrupt-s3|/*:/*:readonly-unlink|/*:/*:readonly-unlink-s3|/*:/*:readonly-prefix|/*:/*:readonly-prefix-s3|/*:/*:readonly-prefix-stale-s3|/*:/*:verified-payload-s3|/*:/*:mirror-overflow-s3|/*:/*:mirror-readback|/*:/*:mirror-stop-put|/*:/*:mirror-stop-get|/*:/*:mirror-stale-put|/*:/*:mirror-stale-get|/*:/*:canonical-slot-reuse|/*:/*:pack-start-refusal) ;;
    *) echo 'usage: unshare --mount --propagation private sh run.sh /absolute/tidefsctl /absolute/new-scratch [race|hole-refill|hole-refill-control|growth-refusal|growth-refusal-new-root|growth-retry|growth-retry-stale|first-prefix|first-prefix-control|first-prefix-new-root|reuse|reuse-short|reuse-boundary|removed-pack|selective-pressure|selective-pressure-s3|reuse-damaged|full|link-space|mirror-capacity|mirror-growth|mirror-quota-retry|retire-sync|custody-limit|custody-control|node-custody|node-custody-loss|node-custody-policy|node-quota-loss|detach-missing|detach-refused|live-refusal-detach|unlink-refusal-detach|retire-header|retire-header-refusal|retire-header-s3|link-sync|link-sync-s3|link-readback-s3|shared-project|shared-inodes|shared-contract|layered|quota-identity|hard-limits|live-hard-limits|hard-inode-limits|quota-owner|live-quota-owner|receipt-quota-owner|receipt-quota-limit|receipt-quota-charge|install-pack-charge|retire-quota-owner|retire-quota-charge|unmarked-quota-owner|legacy-quota-owner|stage-quota-identity|payload-fault|wrong-inode-read|busy-directory|anonymous-stage|anonymous-write-eio|anonymous-sync-eio|anonymous-sync-eio-control|readonly-tier|readonly-tier-s3|wait-interrupt|wait-interrupt-s3|readonly-unlink|readonly-unlink-s3|readonly-prefix|readonly-prefix-s3|readonly-prefix-stale-s3|verified-payload-s3|mirror-overflow-s3|mirror-readback|mirror-stop-put|mirror-stop-get|mirror-stale-put|mirror-stale-get|canonical-slot-reuse|pack-start-refusal]' >&2; exit 2;;
esac
test "${TIDEFS_TEST_ISOLATED_UBLK-}" = 1
test "$(id -u)" = 0
test "$(readlink /proc/self/ns/mnt)" != "$(readlink /proc/1/ns/mnt)"
test -c /dev/ublk-control
test -z "$(find /sys/class/block -maxdepth 1 -name 'ublkb*')"
if [ "${3-}" = canonical-slot-reuse ] || [ "${3-}" = payload-fault ]; then
    test -d /sys/class/ublk-char
    test -z "$(ls -A /sys/class/ublk-char)"
fi
test -x "$1"
case ${3-} in
    *-s3) case ${TIDEFS_TEST_VERSITYGW-} in /*) test -x "$TIDEFS_TEST_VERSITYGW";; *) exit 2;; esac;;
esac
case ${3-} in link-space|readonly-tier|readonly-tier-s3|payload-fault|shared-inodes|hard-inode-limits) command -v strace >/dev/null;; esac
mkdir -m 700 -- "$2"
root=$(realpath "$2")
tier=$root/tier
mkdir "$tier"
owned_loop=
owned_mapper=
cleanup() {
    if mountpoint -q "$tier"; then umount "$tier"; fi
    if [ -n "$owned_mapper" ]; then dmsetup remove "$owned_mapper" || return; fi
    if [ -n "$owned_loop" ]; then losetup --detach "$owned_loop"; fi
}
trap cleanup EXIT
truncate -s 64M "$root/tier.img"
case ${3-} in full) reserved=0;; *) reserved=5;; esac
case ${3-} in
    node-quota-loss|busy-directory|layered|quota-identity|hard-limits|live-hard-limits|hard-inode-limits|quota-owner|live-quota-owner|receipt-quota-owner|receipt-quota-limit|receipt-quota-charge|install-pack-charge|retire-quota-owner|retire-quota-charge|unmarked-quota-owner|legacy-quota-owner|stage-quota-identity|mirror-quota-retry) types=grpquota:prjquota; options=loop,grpquota,prjquota;;
    *) types=prjquota; options=loop,prjquota;;
esac
mkfs.ext4 -F -b 4096 -m "$reserved" -O quota,project -E "quotatype=$types" "$root/tier.img"
if [ "${3-}" = payload-fault ]; then
    command -v dmsetup >/dev/null
    owned_loop=$(losetup --find --show "$root/tier.img")
    sectors=$(blockdev --getsz "$owned_loop")
    nonce=$(printf '%s' "$root" | sha256sum | cut -c1-16)
    name=tfs-pack-fault-$nonce
    dmsetup create "$name" --table "0 $sectors linear $owned_loop 0"
    owned_mapper=$name
    export TIDEFS_FAULT_MAPPER="$name" TIDEFS_FAULT_LOOP="$owned_loop" TIDEFS_FAULT_SECTORS="$sectors"
    mount -t ext4 -o prjquota "/dev/mapper/$name" "$tier"
    cc -Wall -Wextra -Werror -o "$root/frame-sector" "$here/frame-sector.c"
elif [ "${3-}" = hard-limits ]; then
    # Keep the same device pinned across the accounting-only mount.
    owned_loop=$(losetup --find --show "$root/tier.img")
    mount -t ext4 -o grpquota,prjquota "$owned_loop" "$tier"
else
    mount -o "$options" "$root/tier.img" "$tier"
fi
dev=$(findmnt -no SOURCE --target "$tier")
if [ "${3-}" = payload-fault ]; then
    test "$(realpath "$dev")" = "$(realpath "/dev/mapper/$owned_mapper")"
else
    case $dev in /dev/loop[0-9]*) ;; *) echo 'expected disposable loop' >&2; exit 1;; esac
fi
mkdir "$tier/a" "$tier/b"
chattr -p 21 +P "$tier/a"
cc -Wall -Wextra -Werror -o "$root/quota" "$here/quota.c"
if [ "${3-}" = shared-project ] || [ "${3-}" = shared-inodes ] || [ "${3-}" = anonymous-stage ] || [ "${3-}" = shared-contract ]; then
    chattr -p 21 +P "$tier/b"
    case ${3-} in shared-contract) shared_kib=32;; shared-inodes) shared_kib=64;; *) shared_kib=20;; esac
    "$root/quota" "$dev" 21 "$shared_kib"
    if [ "${3-}" = shared-inodes ]; then "$root/quota" --inodes "$dev" 21 3; fi
else
    chattr -p 22 +P "$tier/b"
    case ${3-} in node-quota-loss) left_kib=20;; mirror-readback) left_kib=1024;; custody-*) left_kib=64;; quota-owner|live-quota-owner|receipt-quota-owner|receipt-quota-limit|receipt-quota-charge|retire-quota-owner|retire-quota-charge|unmarked-quota-owner|legacy-quota-owner|stage-quota-identity) left_kib=20;; install-pack-charge) left_kib=40;; reuse|reuse-boundary|full|link-space|detach-missing|detach-refused) left_kib=40;; reuse-damaged) left_kib=52;; anonymous-*-eio*|reuse-short|removed-pack|selective-pressure|selective-pressure-s3|readonly-prefix*|live-refusal-detach|unlink-refusal-detach) left_kib=28;; *) left_kib=16;; esac
    "$root/quota" "$dev" 21 "$left_kib"
    "$root/quota" "$dev" 22 40
fi
case ${3-} in
    node-quota-loss|busy-directory|layered|quota-identity|hard-limits|live-hard-limits|hard-inode-limits|quota-owner|live-quota-owner|receipt-quota-owner|receipt-quota-limit|receipt-quota-charge|install-pack-charge|retire-quota-owner|retire-quota-charge|unmarked-quota-owner|legacy-quota-owner|stage-quota-identity|mirror-quota-retry)
        chgrp 24601 "$tier/a" "$tier/b"
        chmod g+s "$tier/a" "$tier/b"
        group_kib=32
        if [ "${3-}" = node-quota-loss ]; then group_kib=28; fi
        if [ "${3-}" = retire-quota-owner ] || [ "${3-}" = retire-quota-charge ] || [ "${3-}" = receipt-quota-owner ] || [ "${3-}" = receipt-quota-limit ] || [ "${3-}" = receipt-quota-charge ] || [ "${3-}" = install-pack-charge ]; then group_kib=48; fi
        "$root/quota" --group "$dev" 24601 "$group_kib";;
esac
# Launch with CAP_SYS_RESOURCE. Only TideFS's pack writer should drop it.
case ${3-} in
    anonymous-*-eio*)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/hold-stage-sync.so" "$here/hold-stage-sync.c" -ldl;;
    mirror-readback)
        cc -Wall -Wextra -Werror -fPIC -shared -DTIDEFS_COUNT_REALLOC -DTIDEFS_PROBE_MINIMUM \
            -DTIDEFS_PROBE_BYTES=524288 -o "$root/readback-alloc.so" "$here/../auxiliary-pack-zvol/frame-alloc.c";;
    pack-start-refusal)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/refuse-queue-open.so" "$here/refuse-queue-open.c" -ldl;;
    verified-payload-s3)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/hold-mirror-read.so" "$here/hold-mirror-read.c" -ldl;;
    wait-interrupt|wait-interrupt-s3)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/wait-signal.so" "$here/wait-signal.c";;
    race|hole-refill|hole-refill-control|growth-refusal|growth-refusal-new-root|growth-retry|growth-retry-stale|first-prefix|first-prefix-control|first-prefix-new-root|shared-project|shared-contract|layered|hard-limits|mirror-growth|anonymous-stage|removed-pack|node-quota-loss)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/hold-edquot.so" "$here/hold-edquot.c";;
    link-sync|link-sync-s3|link-readback-s3|receipt-quota-owner|receipt-quota-limit|receipt-quota-charge|install-pack-charge|readonly-prefix*)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/hold-link-sync.so" "$here/hold-link-sync.c" -ldl;;
    retire-header|retire-header-refusal|retire-header-s3|live-refusal-detach)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/hold-retire-header.so" "$here/hold-retire-header.c" -ldl;;
    retire-sync|custody-*|node-custody*)
        cc -Wall -Wextra -Werror -fPIC -shared -o "$root/hold-retire-sync.so" "$here/hold-retire-sync.c" -ldl;;
esac
if [ "${3-}" = anonymous-stage ] || [ "${3-}" = quota-identity ] || [ "${3-}" = live-hard-limits ] || [ "${3-}" = hard-inode-limits ] || [ "${3-}" = live-quota-owner ] || [ "${3-}" = unmarked-quota-owner ] || [ "${3-}" = legacy-quota-owner ] || [ "${3-}" = stage-quota-identity ]; then
    cc -Wall -Wextra -Werror -fPIC -shared -o "$root/hold-stage-sync.so" "$here/hold-stage-sync.c" -ldl
fi
if [ "$#" -eq 3 ]; then
    python3 -I "$here/run.py" "$1" "$root" "$dev" "$3"
else
    python3 -I "$here/run.py" "$1" "$root" "$dev"
fi
cleanup
owned_mapper=
owned_loop=
test -z "$(losetup -j "$root/tier.img")"
test -z "$(find /sys/class/block -maxdepth 1 -name 'ublkb*')"
