// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

/// Magic bytes identifying a TideFS pool label.
pub const POOL_LABEL_MAGIC: [u8; 4] = *b"VBFS";

/// Size of each label copy on disk (256 KiB).
pub const POOL_LABEL_SIZE: usize = 256 * 1024;
