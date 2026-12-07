#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run ONLY in the designated disposable kernel VM. $1 is the module,
# $2 is the real pack_image_fixture.rs output copied into the guest.
set -eu
[ "${TIDEFS_PRIVATE_KMOD_GUEST:-}" = 1 ] || exit 2
mod=$1; fixture=$2; B=/bin/busybox; f=/dev/tidefs_volume_pack
[ ! -e "$f" ] && [ ! -L "$f" ] && [ ! -e /dev/tidefs ] && [ ! -e /sys/class/block/tidefs ] || exit 2
load() { $B insmod "$mod" pack_sectors="$1" pack_id0="$2" pack_id1="$b" pack_id2="$c" pack_id3="$d"; }
refuse(){ if load "$1" "$2";then echo 'unexpected pack admission';exit 1;fi; [ ! -e /sys/class/block/tidefs ]; }
(set -C; : > "$f")
trap '$B rm -f "$f"' EXIT
read -r a b c d < "$fixture/wrong-words"; $B cp "$fixture/wrong-row.pack" "$f"; refuse 32 "$a"
read -r a b c d < "$fixture/words"
$B rm "$f"; $B ln -s "$fixture/source.pack" "$f"; refuse 32 "$a"; $B rm "$f"
$B cp "$fixture/source.pack" "$f"
wrong=0; [ "$a" = 0x0000000000000000 ] && wrong=1
refuse 32 "$wrong"
refuse 24 "$a"
# Damage last body only; the intact header still has the expected pack ID.
printf X | $B dd of="$f" bs=1 seek=20546 conv=notrunc 2>/dev/null
refuse 32 "$a"
$B cp "$fixture/source.pack" "$f"; load 32 "$a"
[ "$($B cat /sys/block/tidefs/ro)" = 1 ];[ "$($B cat /sys/block/tidefs/size)" = 32 ]
exec 3</dev/tidefs
# Holding the block description must pin the live module and the image.
if $B rmmod tidefs_block_kmod 2>/dev/null;then exit 1;fi
$B rm "$f"
$B dd <&3 of=/tmp/image bs=4096 count=4 2>/dev/null
$B cmp /tmp/image "$fixture/expected"
if $B dd if=/dev/zero of=/dev/tidefs bs=512 count=1 2>/dev/null;then exit 1;fi
# Direct I/O bypasses the block page cache on a fresh FD after unlink.
$B dd if=/dev/tidefs iflag=direct of=/tmp/direct bs=16384 count=1 2>/dev/null
$B cmp /tmp/direct "$fixture/expected";exec 3<&-
$B rmmod tidefs_block_kmod
[ ! -e /sys/class/block/tidefs ];refuse 32 "$a"
echo 'KMOD-PACK: wrong ID/length/body/ordinal and symlink refused; 16384 verified bytes after source unlink, held FD pins module, direct reads match, writes refused'
