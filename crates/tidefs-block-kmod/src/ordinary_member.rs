// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Whole-device custody and checked label/Store identity for ordinary media.
//! Ordinary block reads retain this exact lower claim until queue teardown.

use crate::blake3;
use core::{ffi::c_void, ptr::NonNull};
use kernel::{
    error::{code, from_err_ptr},
    prelude::*,
};

// Read-only admission shares these codecs; their other callers also write them.
#[allow(dead_code)]
#[path = "../../tidefs-types-pool-label-core/src/label_wire.rs"]
mod label_wire;
#[allow(dead_code)]
#[path = "../../tidefs-local-object-store/src/store/raw_member_wire.rs"]
mod raw_member_wire;
#[allow(dead_code)]
#[path = "../../tidefs-local-object-store/src/store/raw_receipt_wire.rs"]
mod raw_receipt_wire;

#[allow(dead_code)]
#[path = "../../tidefs-dataset-catalog/src/catalog_wire.rs"]
mod catalog_wire;
#[path = "ordinary_catalog.rs"]
mod ordinary_catalog;
#[path = "ordinary_checkpoint.rs"]
mod ordinary_checkpoint;
#[path = "ordinary_publish.rs"]
mod ordinary_publish;
#[path = "ordinary_receipt.rs"]
mod ordinary_receipt;
#[path = "ordinary_root.rs"]
mod ordinary_root;
#[path = "ordinary_retirement.rs"]
mod ordinary_retirement;
#[path = "ordinary_rollover.rs"]
mod ordinary_rollover;
#[path = "ordinary_volume.rs"]
mod ordinary_volume;
#[path = "ordinary_write_graph.rs"]
mod ordinary_write_graph;
#[path = "../../tidefs-local-object-store/src/placement_receipt_wire.rs"]
mod placement_receipt_wire;
#[path = "../../tidefs-local-object-store/src/pool_keys_wire.rs"]
mod pool_keys_wire;
#[allow(dead_code)]
#[path = "../../tidefs-pool-runtime/src/pool_root_wire.rs"]
mod pool_root_wire;
#[path = "../../tidefs-pool-runtime/src/snapshot_root_wire.rs"]
mod snapshot_root_wire;
#[allow(dead_code)] // Native and userspace share the wire codec.
#[path = "../../tidefs-local-object-store/src/store/raw_inventory_wire.rs"]
mod raw_inventory_wire;
#[allow(dead_code)] // Native still refuses serial chains.
#[path = "../../tidefs-local-object-store/src/store/raw_span_wire.rs"]
mod raw_span_wire;
#[allow(dead_code)] // Headers, footers and digests are also emitted and decoded by Store.
#[path = "../../tidefs-local-object-store/src/record_wire.rs"]
mod record_wire;
#[path = "../../tidefs-placement-planner/src/replay_seal_wire.rs"]
mod replay_seal_wire;
#[path = "../../tidefs-pool-runtime/src/volume_keys_wire.rs"]
#[allow(dead_code)]
mod volume_keys_wire;
#[path = "../../tidefs-pool-runtime/src/volume_map_wire.rs"]
mod volume_map_wire;
#[allow(dead_code)]
#[path = "../../tidefs-pool-runtime/src/volume_root_wire.rs"]
mod volume_root_wire;
pub(super) use ordinary_volume::Disk;
use record_wire::RECORD_HEADER_LEN_U64;

use label_wire::{features, PoolLabelV1, PoolRedundancyPolicy, PoolState, POOL_LABEL_SIZE};
use raw_receipt_wire::BlockStoreIdentity;

unsafe extern "C" {
    fn tidefs_block_ordinary_write() -> bool;
    fn tidefs_block_ordinary_target() -> *const core::ffi::c_char;
    fn tidefs_claim_ordinary_member(fd: u32, bytes: *mut u64, write: bool) -> *mut c_void;
    fn tidefs_write_ordinary_member(
        file: *mut c_void,
        at: u64,
        buf: *const u8,
        len: usize,
    ) -> isize;
    fn tidefs_sync_ordinary_member(file: *mut c_void) -> i32;
    fn tidefs_release_ordinary_member(file: *mut c_void);
    fn tidefs_read_ordinary_member(file: *mut c_void, at: u64, out: *mut u8, len: usize) -> isize;
}

struct Member {
    file: NonNull<c_void>,
    bytes: u64,
}

impl Drop for Member {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the restricted file reference.
        unsafe { tidefs_release_ordinary_member(self.file.as_ptr()) }
    }
}

impl Member {
    fn claim(fd: u32, write: bool) -> Result<Self> {
        let mut bytes = 0;
        // SAFETY: valid mutable out parameter; C performs the fd lookup in the caller.
        let file = from_err_ptr(unsafe { tidefs_claim_ordinary_member(fd, &mut bytes, write) })?;
        Ok(Self {
            file: NonNull::new(file).ok_or(code::EIO)?,
            bytes,
        })
    }

    fn write_exact(&mut self, at: u64, buf: &[u8]) -> Result<()> {
        if at
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(code::EIO);
        }
        // SAFETY: only the ordered owner lends a live claimed file and this
        // immutable, bounded slice. Short writes are never retried here.
        let n = unsafe {
            tidefs_write_ordinary_member(self.file.as_ptr(), at, buf.as_ptr(), buf.len())
        };
        if n != buf.len() as isize {
            return Err(code::EIO);
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        // SAFETY: the unique claim survives this synchronous call.
        let n = unsafe { tidefs_sync_ordinary_member(self.file.as_ptr()) };
        if n != 0 {
            return Err(code::EIO);
        }
        Ok(())
    }

    fn read_exact(&self, at: u64, out: &mut [u8]) -> Result<()> {
        if at
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(code::EIO);
        }
        // SAFETY: the live claim is borrowed; the checked slice may be filled once.
        let n = unsafe {
            tidefs_read_ordinary_member(self.file.as_ptr(), at, out.as_mut_ptr(), out.len())
        };
        if n != out.len() as isize {
            return Err(code::EIO);
        }
        Ok(())
    }
}

fn dirty() -> Error {
    Error::from_errno(-(kernel::bindings::EUCLEAN as i32))
}

pub(super) fn unsupported() -> Error {
    Error::from_errno(-(kernel::bindings::EOPNOTSUPP as i32))
}

const LABEL_PREFIX: usize = 4096;

fn clean_label(bytes: &[u8], capacity: u64) -> Result<PoolLabelV1> {
    let label = label_wire::decode_label(bytes).map_err(|_| dirty())?;
    let known = features::DEVICE_CLASS_AWARE
        | features::DEVICE_HEALTH_STATE
        | features::SPARE_POLICY_SUPPORTED
        | features::POOL_REDUNDANCY_POLICY
        | features::DEVICE_LAYOUT_V1
        | features::TOPOLOGY_ROSTER_V1;
    if label.pool_state != PoolState::Exported
        || label.device_index != 0
        || label.device_count != 1
        || !label.device_class.is_data_bearing()
        || label.pool_guid == [0; 16]
        || label.device_guid == [0; 16]
        || label.pool_name_str().is_empty()
        || label.device_capacity_bytes != capacity
        || label.redundancy_policy != (PoolRedundancyPolicy::Replicated { copies: 1 })
        || label.features_incompat != features::POOL_LABEL_V1
        || label.features_ro_compat != 0
        || label.features_compat & !known != 0
        || label.device_health != 0
        || label.system_area_size == 0
        || label
            .system_area_pointer
            .checked_add(label.system_area_size)
            != Some(raw_receipt_wire::FORMAT_OFFSET)
    {
        return Err(unsupported());
    }
    Ok(label)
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
    Option<ordinary_receipt::WriteBase>,
)> {
    let target = core::str::from_utf8(target().to_bytes()).map_err(|_| code::EINVAL)?;
    let (pool, name) = target.split_once('/').ok_or(code::EINVAL)?;
    if pool.is_empty() || pool.len() > 63 || name.contains('@') {
        return Err(code::EINVAL);
    }
    catalog_wire::validate_path(name).map_err(|_| code::EINVAL)?;
    let data_limit = member
        .bytes
        .checked_sub(POOL_LABEL_SIZE as u64)
        .ok_or(dirty())?;
    if data_limit <= raw_receipt_wire::DATA_START || member.bytes % 512 != 0 {
        return Err(dirty());
    }
    let mut scratch = KVVec::from_elem(0u8, 2 * LABEL_PREFIX, GFP_KERNEL)?;
    let (a, b) = scratch.as_mut_slice().split_at_mut(LABEL_PREFIX);
    member.read_exact(0, a)?;
    member.read_exact(data_limit, b)?;
    // Exact agreement includes extensions and prevents accepting either of
    // two different individually well-formed labels as clean export authority.
    if a != b {
        return Err(dirty());
    }
    let label = clean_label(a, member.bytes)?;
    if pool != label.pool_name_str() {
        pr_info!("ordinary member: requested Pool name does not match the held member\n");
        return Err(code::ENOENT);
    }
    let mut header = [0; raw_receipt_wire::FORMAT_HEADER_LEN as usize];
    member.read_exact(raw_receipt_wire::FORMAT_OFFSET, &mut header)?;
    let id = BlockStoreIdentity {
        pool_guid: label.pool_guid,
        device_guid: label.device_guid,
    };
    if raw_member_wire::decode(&header).map_err(|_| dirty())? != Some(id) {
        return Err(dirty());
    }
    let mut destroy = [0; 32];
    member.read_exact(raw_member_wire::DESTROY_INTENT_OFFSET, &mut destroy)?;
    if destroy != [0; 32] {
        return Err(dirty());
    }
    drop(scratch);
    ordinary_receipt::check(
        member,
        data_limit,
        id,
        label.topology_generation.max(1),
        name,
        write,
    )
}
