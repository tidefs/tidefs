#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Compile the write_iter entry and its direct path, including both lock boundaries.
set -eu
src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
shim="$src/../../crates/tidefs-kmod-posix-vfs/tidefs_posix_vfs_shim.c"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
awk '/^static ssize_t tidefs_posix_vfs_file_direct_engine_write\(/,/^}/; /^static ssize_t tidefs_posix_vfs_file_write_iter\(/,/^}/' "$shim" > "$work/write.inc"
cc -std=c11 -O2 -Wall -Wextra -Werror -I"$work" "$src/test_direct_write.c" -o "$work/check"
"$work/check"
