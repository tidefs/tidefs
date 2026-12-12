// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Ordinary block-device adapter of the shared kernel Pool reader.
use crate::blake3;
use crate::ordinary::{
    catalog_wire, checkpoint as ordinary_checkpoint, dirty, object as ordinary_object,
    placement as ordinary_root, placement_receipt_wire, pool_keys_wire, pool_root_wire,
    raw_inventory_wire, raw_receipt_wire, raw_span_wire, receipt as ordinary_receipt, record_wire,
    replay_seal_wire, unsupported, Member,
};
use core::ffi::c_void;
use kernel::{error::code, prelude::*};

#[path = "ordinary_publish.rs"]
mod ordinary_publish;
#[path = "ordinary_retirement.rs"]
mod ordinary_retirement;
#[path = "ordinary_rollover.rs"]
mod ordinary_rollover;
#[path = "ordinary_volume.rs"]
mod ordinary_volume;
#[path = "ordinary_volume_admission.rs"]
mod ordinary_volume_admission;
#[path = "ordinary_write_graph.rs"]
mod ordinary_write_graph;
#[allow(dead_code)]
#[path = "../../tidefs-pool-runtime/src/snapshot_root_wire.rs"]
mod snapshot_root_wire;
#[allow(dead_code)]
#[path = "../../tidefs-pool-runtime/src/volume_keys_wire.rs"]
mod volume_keys_wire;
#[allow(dead_code)]
#[path = "../../tidefs-pool-runtime/src/volume_map_wire.rs"]
mod volume_map_wire;
#[allow(dead_code)]
#[path = "../../tidefs-pool-runtime/src/volume_root_wire.rs"]
mod volume_root_wire;
pub(super) use ordinary_volume::Disk;

unsafe extern "C" {
    fn tidefs_block_ordinary_write() -> bool;
    fn tidefs_block_ordinary_target() -> *const core::ffi::c_char;
    fn tidefs_write_ordinary_member(
        file: *mut c_void,
        at: u64,
        buf: *const u8,
        len: usize,
    ) -> isize;
    fn tidefs_sync_ordinary_member(file: *mut c_void) -> i32;
}

impl Member {
    fn write_exact(&mut self, at: u64, buf: &[u8]) -> Result<()> {
        if at
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.byte_len())
        {
            return Err(code::EIO);
        }
        // SAFETY: only the ordered owner lends a live claimed file and this
        // immutable, bounded slice. Short writes are never retried here.
        let n = unsafe { tidefs_write_ordinary_member(self.as_raw(), at, buf.as_ptr(), buf.len()) };
        if n != buf.len() as isize {
            return Err(code::EIO);
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        // SAFETY: the unique claim survives this synchronous call.
        let n = unsafe { tidefs_sync_ordinary_member(self.as_raw()) };
        if n != 0 {
            return Err(code::EIO);
        }
        Ok(())
    }
}

pub(super) fn write_requested() -> bool {
    // SAFETY: immutable after module parameter parsing.
    unsafe { tidefs_block_ordinary_write() }
}

pub(super) fn target() -> &'static kernel::str::CStr {
    // SAFETY: module parameters are immutable after parsing. C owns the
    // static NUL-terminated buffer and holds it for the life of the module.
    unsafe { kernel::str::CStr::from_char_ptr(tidefs_block_ordinary_target().cast()) }
}

#[inline(never)]
fn open(
    member: &Member,
    write: bool,
) -> Result<(
    ordinary_volume::Verified,
    Option<ordinary_volume_admission::WriteBase>,
)> {
    let target = core::str::from_utf8(target().to_bytes()).map_err(|_| code::EINVAL)?;
    let (pool, name) = target.split_once('/').ok_or(code::EINVAL)?;
    if pool.is_empty() || pool.len() > 63 || name.contains('@') {
        return Err(code::EINVAL);
    }
    catalog_wire::validate_path(name).map_err(|_| code::EINVAL)?;
    ordinary_volume_admission::check(member, pool, name, write)
}
