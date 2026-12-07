#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Compile the Kbuild-only read loop itself with bounded host callbacks.
set -eu
src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
shim="$src/../../crates/tidefs-kmod-posix-vfs/tidefs_posix_vfs_shim.c"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
awk '/^static loff_t tidefs_posix_vfs_last_byte\(/,/^}/; /^static ssize_t tidefs_posix_vfs_file_direct_engine_read\(/,/^}/' "$shim" > "$work/direct.inc"
cc -std=c11 -O2 -Wall -Wextra -Werror -I"$work" "$src/test_direct_read.c" -o "$work/check"
"$work/check"
