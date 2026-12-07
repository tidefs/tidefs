#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Exercise the Kbuild storage writer itself, without a block device.
set -eu
src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
engine="$src/../../crates/tidefs-kmod-posix-vfs/tidefs_posix_vfs_main.rs"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
{
    echo 'impl Engine {'
    awk '/^    fn (live_data_byte_offset|valid_sector_size|write_live_entry_to_storage)\(/,/^    }/' "$engine"
    echo '}'
} > "$work/writer.rs"
WRITER_RS="$work/writer.rs" "${RUSTC:-rustc}" --edition=2021 --test "$src/test_sector_write.rs" -o "$work/check"
"$work/check"
