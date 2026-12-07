#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Disposable ext4+verity guest. $1 module, $2 userspace pack fixture, $3
# empty scratch ext4 directory on a small separate volume, $4 helper, $5 CLI.
# Configure only the private scratch ext4 with reserved_clusters=0 before
# starting; allocator reserves otherwise permit ENOSPC without exact overlap.
set -eu
[ "${TIDEFS_PRIVATE_KMOD_GUEST:-}" = 1 ] || exit 2
mod=$1; fixture=$2; work=$3; helper=$4; ctl=$5; B=/bin/busybox; disk=/dev/tidefs
[ ! -e "$disk" ] || exit 2
$B mkdir "$work/move"; cd "$work/move"
# Pre-allocate the fixed staging budget before pressure, not on demand.
$B dd if=/dev/zero of=staging bs=4096 count=32 2>/dev/null
for name in old new wrong;do $B cp "$fixture/source.pack" "$name";done
printf 'X' | $B dd of=wrong bs=1 seek=20546 conv=notrunc 2>/dev/null
read -r a b c d < "$fixture/words"
load(){ $B insmod "$mod" 8<"$1" pack_fd=8 pack_sectors=32 pack_id0="$a" pack_id1="$b" pack_id2="$c" pack_id3="$d"; }
status(){ "$ctl" block pack-move status "$disk"; }
submit(){ "$ctl" block pack-move submit "$disk" "$1" --instance "$id" --epoch "$2"; }
field(){ echo "$s" | $B tr ' ' '\n' | $B sed -n "s/^$1=//p"; }
idle(){ n=0;while [ "$n" -lt 100 ];do s=$(status); [ "$(field phase)" != idle ] || return 0;n=$((n+1));$B sleep .02;done;return 1; }
if load old;then exit 1;fi; [ ! -e "$disk" ]
for name in old new wrong;do "$helper" seal "$name";done
load old; s=$(status);id=$(field instance);old=$($B stat -c %i old);new=$($B stat -c %i new);[ "$old" != "$new" ];[ "$(field inode)" = "$old" ];[ "$(field epoch)" = 1 ]
submit old 1;idle;[ "$(field last_errno)" = 114 ];[ "$(field publishes)" = 0 ]
submit wrong 2;idle;[ "$(field last_errno)" = 5 ];[ "$(field inode)" = "$old" ];[ "$(field publishes)" = 0 ]
if submit new 2;then exit 1;fi
# A distinct sealed replacement already exists. Only the module still pins old.
$B sync
"$helper" hold "$fixture/expected" "$PWD" & child=$!
wait_marker(){ n=0;while [ ! -e "$1" ];do kill -0 "$child"; n=$((n+1));[ "$n" -lt 200 ];$B sleep .05;done; }
wait_marker /tmp/native-move-ready
submit new 3;idle;[ "$(field last_errno)" = 0 ];[ "$(field publishes)" = 1 ];[ "$(field epoch)" = 4 ];[ "$(field inode)" = "$new" ];[ "$(field instance)" = "$id" ];echo "KMOD-MOVE: $s (was inode=$old)"
$B touch /tmp/native-move-published;wait_marker /tmp/native-move-allocated
# The probe keeps its reallocated blocks. Recycle the space of the test's
# rejected replica and the 128 KiB staging allowance; never shrink the filler.
$B rm wrong staging; $B sync; epoch=4
while [ "$epoch" -lt 36 ]; do
    $B cp "$fixture/source.pack" next; "$helper" seal next
    ino=$($B stat -c %i next); [ "$ino" != "$(field inode)" ]
    submit next "$epoch";idle;epoch=$((epoch+1))
    [ "$(field epoch)" = "$epoch" ]; [ "$(field publishes)" = "$((epoch-3))" ]
    [ "$(field inode)" = "$ino" ];[ "$(field last_errno)" = 0 ];[ "$(field instance)" = "$id" ]
    $B mv -f next new; $B sync
 done
echo "KMOD-CHURN: $s (32 more moves on the original device)"
$B touch /tmp/native-move-done;wait "$child"
$B rmmod tidefs_block_kmod
# A token from the previous registration is not authority, even at epoch 1.
load new;if submit new 1;then exit 1;fi;s=$(status);[ "$(field instance)" != "$id" ];[ "$(field publishes)" = 0 ];$B rmmod tidefs_block_kmod
