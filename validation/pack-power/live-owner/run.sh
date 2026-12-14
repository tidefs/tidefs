#!/bin/bash
set -euo pipefail
# Run only on a disposable Linux host with KVM and a matching ublk module.
if [[ ($# != 3 && $# != 4) || $(id -u) != 0 ]]; then
    echo "usage (as root in disposable Linux QA): $0 NEW_DIRECTORY TIDEFSCTL KERNEL [placement|cold-custody|cold-nbd-backing|volatile-backing|null-blk-backing|null-blk-named-backing|scsi-debug-backing|dm-snapshot-backing|ext4-barrier-backing|ext4-barrier-loop-backing|btrfs-barrier-backing|self-backing|sibling-backing|nbd-backing|iscsi-backing|stacked-backing|loop-backing|btrfs-backing|btrfs-loop-backing|ext4-self-journal|ext4-loop-journal|ext4-independent-journal|xfs-self-log|xfs-loop-log|xfs-independent-log|f2fs-loop-backing|retirement|staging-cut|custody-cut|coalesce|coalesce-before|coalesce-after|coalesce-late|unbound|seal-before-name|shared-slice|shared-before|shared-after|shared-wide|shared-wide-before|shared-wide-after|shared-overlap|shared-overlap-before|shared-overlap-after|distinct-over-limit|coalesce-single-fit|coalesce-pressure|coalesce-pressure-before|coalesce-pressure-after|coalesce-quota|coalesce-quota-before|coalesce-quota-after|large-root|retirement-over-budget|raw-key-budget|pack-range-budget|sparse-move|sparse-before|sparse-after|output-subset|output-subset-before|output-subset-after|subset|subset-before|subset-after]" >&2
    exit 2
fi
pack_case=${4:-placement}
case "$pack_case" in
    placement|cold-custody|cold-nbd-backing|volatile-backing|null-blk-backing|null-blk-named-backing|scsi-debug-backing|dm-snapshot-backing|ext4-barrier-backing|ext4-barrier-loop-backing|btrfs-barrier-backing|self-backing|sibling-backing|nbd-backing|iscsi-backing|stacked-backing|loop-backing|btrfs-backing|btrfs-loop-backing|ext4-self-journal|ext4-loop-journal|ext4-independent-journal|xfs-self-log|xfs-loop-log|xfs-independent-log|f2fs-loop-backing|retirement|staging-cut|custody-cut|coalesce|coalesce-before|coalesce-after|coalesce-late|unbound|seal-before-name|shared-slice|shared-before|shared-after|shared-wide|shared-wide-before|shared-wide-after|shared-overlap|shared-overlap-before|shared-overlap-after|distinct-over-limit|coalesce-single-fit|coalesce-pressure|coalesce-pressure-before|coalesce-pressure-after|coalesce-quota|coalesce-quota-before|coalesce-quota-after|large-root|retirement-over-budget|raw-key-budget|pack-range-budget|sparse-move|sparse-before|sparse-after|output-subset|output-subset-before|output-subset-after|subset|subset-before|subset-after) ;;
    *) exit 2;;
esac
here=$(cd "$(dirname "$0")" && pwd -P)
binary=$(realpath -e -- "$2")
kernel=$(realpath -e -- "$3")
test -r "$binary" && test -r "$kernel" && test -c /dev/kvm
mkdir -m 700 -- "$1"
cd -- "$1"
sha256sum "$binary" "$here/init" "$here/fd-check.c" "$here/boot.py"
mkdir -p root/{bin,dev,sys,proc,backing,tmp,run,root,etc}
install "$binary" root/bin/tidefsctl
install /bin/busybox root/bin/busybox
ln -s busybox root/bin/sh
install "$here/init" root/init
install "$here/retirement" root/retirement
install "$here/coalescing" root/coalescing
cc -O2 -Wall -Wextra -Werror -fPIC -shared "$here/retire-cut.c" -ldl -o root/retire-cut.so
case "$pack_case" in
    coalesce-before|coalesce-after|coalesce-pressure-before|coalesce-pressure-after|coalesce-quota-before|coalesce-quota-after|shared-before|shared-after|shared-wide-before|shared-wide-after|shared-overlap-before|shared-overlap-after|subset-before|subset-after|output-subset-before|output-subset-after|sparse-before|sparse-after)
        cc -O2 -fPIC -shared "$here/../../power-cut/checkpoint-cut.c" -ldl -pthread -o root/checkpoint-cut.so;;
esac
cc -Wall -Wextra -Werror -O2 -static "$here/fd-check.c" -o root/bin/fd-check
if [[ $pack_case == coalesce-quota* ]]; then
    cc -Wall -Wextra -Werror -O2 -static "$here/pack-quota.c" -o root/bin/pack-quota
    for module in quota_tree quota_v2; do
        mod=$(modinfo -n "$module")
        case "$mod" in
            '(builtin)') ;;
            *.zst) zstd -dq -c "$mod" > "root/$module.ko";;
            *.ko) install -m 644 "$mod" "root/$module.ko";;
            *) exit 1;;
        esac
    done
fi
ldd "$binary" > ldlibs
if [[ $pack_case == ext4-*-journal ]]; then
    install "$(command -v mke2fs)" root/bin/tfs-mke2fs
    ldd root/bin/tfs-mke2fs >> ldlibs
    install /etc/mke2fs.conf root/etc/mke2fs.conf
    truncate -s32M journal-test.raw
    if [[ $pack_case == ext4-self-journal || $pack_case == ext4-loop-journal ]]; then
        truncate -s16M journal-spare.raw
    fi
fi
if [[ $pack_case == ext4-loop-journal ]]; then
    truncate -s16M root/journal-loop.raw
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 root/journal-loop.raw
fi
if [[ $pack_case == f2fs-loop-backing ]]; then
    mkfs_f2fs=$(realpath -e -- "${MKFS_F2FS:-$(command -v mkfs.f2fs)}")
    install "$mkfs_f2fs" root/bin/tfs-mkfs-f2fs
    ldd "$mkfs_f2fs" >> ldlibs
    mkdir root/f2fs-modules
    i=0
    while read -r action mod; do
        [[ $action == insmod ]]; ((i+=1))
        case "$mod" in
            *.zst) zstd -dq -c "$mod" > "root/f2fs-modules/$i.ko";;
            *.ko) install -m 644 "$mod" "root/f2fs-modules/$i.ko";;
            *) exit 1;;
        esac
    done < <(modprobe --show-depends f2fs)
    truncate -s96M f2fs-data.raw
    truncate -s16M root/f2fs-loop.raw
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 root/f2fs-loop.raw
fi
if [[ $pack_case == xfs-*-log ]]; then
    truncate -s384M xfs-data.raw
    truncate -s64M xfs-log.raw
    mkfs.xfs -fqK -s size=4096 -l "logdev=$PWD/xfs-log.raw,size=64m,sectsize=4096" -d "file=1,name=$PWD/xfs-data.raw,size=384m"
    mod=$(modinfo -n xfs)
    case "$mod" in *.zst) zstd -dq -c "$mod" > root/xfs.ko;; *.ko) install -m 644 "$mod" root/xfs.ko;; *) exit 1;; esac
    if [[ $pack_case != xfs-self-log ]]; then
        truncate -s24M root/xfs-loop.raw
        mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 root/xfs-loop.raw
    fi
fi
if [[ $pack_case == nbd-backing || $pack_case == cold-nbd-backing ]]; then
    qemu_nbd=$(realpath -e -- "${QEMU_NBD:-$(command -v qemu-nbd)}")
    install "$qemu_nbd" root/bin/qemu-nbd
    sha256sum "$qemu_nbd"
    ldd root/bin/qemu-nbd >> ldlibs
    mod=$(modinfo -n nbd)
    case "$mod" in *.zst) zstd -dq -c "$mod" > root/nbd.ko;; *.ko) install -m 644 "$mod" root/nbd.ko;; *) exit 1;; esac
fi
if [[ $pack_case == iscsi-backing ]]; then
    for tool in tgtd tgtadm iscsid iscsiadm; do
        if [[ -n ${ISCSI_TOOLS:-} ]]; then
            tool_path=$(realpath -e -- "$ISCSI_TOOLS/$tool")
        else
            tool_path=$(realpath -e -- "$(command -v "$tool")")
        fi
        install "$tool_path" "root/bin/$tool"
        sha256sum "$tool_path"
        ldd "$tool_path" > iscsi-ldlibs
        if grep -q 'not found' iscsi-ldlibs; then cat iscsi-ldlibs >&2; exit 1; fi
        # Put dependencies from extracted packages on the guest loader path.
        while read -r soname lib; do
            install -D "$lib" "root/lib/x86_64-linux-gnu/$soname"
        done < <(awk '$3 ~ /^\// {print $1, $3}' iscsi-ldlibs)
        awk '$1 ~ /^\// {print}' iscsi-ldlibs >> ldlibs
    done
    mkdir -p root/etc/iscsi root/var/lib/iscsi root/iscsi-modules
    printf 'InitiatorName=iqn.2026-12.test.tidefs:guest\n' >root/etc/iscsi/initiatorname.iscsi
    touch root/etc/iscsi/iscsid.conf
    for name in scsi_transport_iscsi libiscsi libiscsi_tcp iscsi_tcp sd_mod; do
        mod=$(modinfo -n "$name")
        case "$mod" in
            '(builtin)') ;;
            *.zst) zstd -dq -c "$mod" > "root/iscsi-modules/$name.ko";;
            *.ko) install -m 644 "$mod" "root/iscsi-modules/$name.ko";;
            *) exit 1;;
        esac
    done
fi
if [[ $pack_case == stacked-backing || $pack_case == volatile-backing || $pack_case == null-blk*-backing || $pack_case == scsi-debug-backing || $pack_case == dm-snapshot-backing ]]; then
    install /usr/sbin/dmsetup root/bin/dmsetup
    ldd /usr/sbin/dmsetup >> ldlibs
fi
if [[ $pack_case == btrfs-backing || $pack_case == btrfs-loop-backing || $pack_case == btrfs-barrier-backing ]]; then
    # The tools can come from an extracted package without installing it.
    mkfs_btrfs=$(realpath -e -- "${MKFS_BTRFS:-$(command -v mkfs.btrfs)}")
    btrfs=$(realpath -e -- "${BTRFS:-$(command -v btrfs)}")
    install "$btrfs" root/bin/btrfs
    ldd "$btrfs" >> ldlibs
    mkdir root/btrfs-modules
    i=0
    while read -r action mod; do
        [[ $action == insmod ]]; ((i+=1))
        case "$mod" in
            *.zst) zstd -dq -c "$mod" > "root/btrfs-modules/$i.ko";;
            *.ko) install -m 644 "$mod" "root/btrfs-modules/$i.ko";;
            *) exit 1;;
        esac
    done < <(modprobe --show-depends btrfs)
    inner_bytes=16777216
    if [[ $pack_case == btrfs-loop-backing ]]; then
        inner_bytes=33554432
        truncate -s8M root/loop.raw
        mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 root/loop.raw
    fi
    truncate -s "$inner_bytes" root/self.raw
    "$mkfs_btrfs" -q -M -s 4096 -n 4096 -d single -m single -b "$inner_bytes" root/self.raw
fi
! grep -q 'not found' ldlibs
while read -r lib; do install -D "$lib" "root$lib"; done < <(awk '$3 ~ /^\// {print $3} $1 ~ /^\// {print $1}' ldlibs)
mod=$(modinfo -n ublk_drv)
case "$mod" in *.zst) zstd -dq -c "$mod" > root/ublk.ko;; *.ko) install -m 644 "$mod" root/ublk.ko;; *) exit 1;; esac
od -An -v -N32 -tx1 /dev/urandom | tr -d ' \n' >root/test-key
if [[ $pack_case == self-backing || $pack_case == stacked-backing || $pack_case == sibling-backing || $pack_case == nbd-backing || $pack_case == iscsi-backing ]]; then
    mkdir -p inner/packs
    chmod 700 inner/packs
    truncate -s16M root/self.raw
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 -d inner root/self.raw
fi
if [[ $pack_case == dm-snapshot-backing ]]; then
    for module in dm_bufio dm_snapshot; do
        mod=$(modinfo -n "$module")
        case "$mod" in
            *.zst) zstd -dq -c "$mod" > "root/$module.ko";;
            *.ko) install -m 644 "$mod" "root/$module.ko";;
            '(builtin)') ;;
            *) exit 1;;
        esac
    done
    truncate -s32M snapshot-origin.raw
    mkdir -m 700 pack-template pack-template/packs
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 -d pack-template snapshot-origin.raw
    truncate -s64M snapshot-cow.raw cold-cow.raw
fi
if [[ $pack_case == volatile-backing || $pack_case == null-blk*-backing || $pack_case == scsi-debug-backing ]]; then
    module=brd
    case "$pack_case" in
        null-blk*-backing) module=null_blk;;
        scsi-debug-backing) module=scsi_debug;;
    esac
    mod=$(modinfo -n "$module")
    case "$mod" in
        *.zst) zstd -dq -c "$mod" > "root/$module.ko";;
        *.ko) install -m 644 "$mod" "root/$module.ko";;
        *) exit 1;;
    esac
    truncate -s16M root/volatile.raw
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 root/volatile.raw
fi
if [[ $pack_case == loop-backing ]]; then
    mkdir inner
    truncate -s8M inner/backing.img
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 inner/backing.img
    truncate -s16M root/self.raw
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 -d inner root/self.raw
fi
(cd root; find . -print0 | cpio --null --quiet -o -H newc | gzip -1) > boot.gz
truncate -s272M member.raw
truncate -s128M backing.raw
printf 'label: gpt\nunit: sectors\n\nstart=2048, size=524288, type=linux\n' | sfdisk --quiet member.raw
if [[ $pack_case == btrfs-backing || $pack_case == btrfs-barrier-backing ]]; then
    "$mkfs_btrfs" -q -s 4096 backing.raw
elif [[ $pack_case == coalesce-quota* ]]; then
    mkfs.ext4 -q -b4096 -m 0 -O verity,quota,project -E quotatype=prjquota backing.raw
else
    mkfs.ext4 -q -b4096 -m 0 -O verity backing.raw
fi
if [[ $pack_case == loop-backing || $pack_case == btrfs-loop-backing || $pack_case == ext4-barrier-loop-backing ]]; then
    # Keep the independent loop's image below a separate virtio filesystem.
    truncate -s32M independent.img
    mkfs.ext4 -q -b4096 -m 0 -O verity -E lazy_itable_init=0,lazy_journal_init=0 independent.img
    debugfs -w -R 'write independent.img /independent.img' backing.raw
fi
python3 "$here/boot.py" "$kernel" "$pack_case"
sha256sum write.console cold.console
