// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! FUSE close flush is not the final durability barrier. A caller must retain
//! dirty ownership until its later synchronization succeeds.

use tidefs_types_vfs_core::{EngineFileHandle, Errno, RequestCtx};
use tidefs_vfs_engine::{FlushEffect, VfsEngine};

/// Move pending bytes through the engine, maintaining the FUSE flush errno policy.
pub fn flush_file_handle(
    engine: &dyn VfsEngine,
    handle: &EngineFileHandle,
    ctx: &RequestCtx,
) -> Result<FlushEffect, Errno> {
    engine.flush_with_effect(handle, ctx).map_err(flush_errno)
}

pub(crate) fn flush_errno(errno: Errno) -> Errno {
    match errno {
        Errno::ENOSPC | Errno::EINTR => errno,
        _ => Errno::EIO,
    }
}
