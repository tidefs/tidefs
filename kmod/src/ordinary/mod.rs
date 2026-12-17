// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded ordinary Pool admission shared by kernel carriers. This does not
//! publish mounts or disks or implement dataset graph edits.
#![allow(dead_code)] // Not all wire operations are used by both carriers.

use crate::blake3;
use core::{ffi::c_void, ptr::NonNull, sync::atomic::{AtomicI64, Ordering::Relaxed}};
use kernel::{
    error::{code, from_err_ptr},
    prelude::*,
};

pub(crate) mod append;
pub(crate) mod catalog;
#[path = "../../../crates/tidefs-dataset-catalog/src/catalog_wire.rs"]
pub(crate) mod catalog_wire;
pub(crate) mod checkpoint;
pub(crate) mod frame;
#[path = "../../../crates/tidefs-types-pool-label-core/src/label_wire.rs"]
pub(crate) mod label_wire;
pub(crate) mod object;
pub(crate) mod placement;
#[path = "../../../crates/tidefs-local-object-store/src/placement_receipt_wire.rs"]
pub(crate) mod placement_receipt_wire;
#[path = "../../../crates/tidefs-local-object-store/src/pool_keys_wire.rs"]
pub(crate) mod pool_keys_wire;
#[path = "../../../crates/tidefs-pool-runtime/src/pool_root_wire.rs"]
pub(crate) mod pool_root_wire;
pub(crate) mod publish;
#[path = "../../../crates/tidefs-local-object-store/src/store/raw_inventory_wire.rs"]
pub(crate) mod raw_inventory_wire;
#[path = "../../../crates/tidefs-local-object-store/src/store/raw_member_wire.rs"]
pub(crate) mod raw_member_wire;
#[path = "../../../crates/tidefs-local-object-store/src/store/raw_receipt_wire.rs"]
pub(crate) mod raw_receipt_wire;
#[path = "../../../crates/tidefs-local-object-store/src/store/raw_span_wire.rs"]
pub(crate) mod raw_span_wire;
pub(crate) mod receipt;
#[path = "../../../crates/tidefs-local-object-store/src/record_wire.rs"]
pub(crate) mod record_wire;
#[path = "../../../crates/tidefs-placement-planner/src/replay_seal_wire.rs"]
pub(crate) mod replay_seal_wire;
pub(crate) mod rollover;
use label_wire::{features, PoolLabelV1, PoolRedundancyPolicy, PoolState, POOL_LABEL_SIZE};
use raw_receipt_wire::BlockStoreIdentity;
use record_wire::RECORD_HEADER_LEN_U64;

unsafe extern "C" {
    fn tidefs_claim_ordinary_member(fd: u32, bytes: *mut u64, write: bool) -> *mut c_void;
    fn tidefs_claim_ordinary_file(input: *mut c_void, bytes: *mut u64, write: bool) -> *mut c_void;
    fn tidefs_release_ordinary_member(file: *mut c_void);
    fn tidefs_read_ordinary_member(file: *mut c_void, at: u64, out: *mut u8, len: usize) -> isize;
    fn tidefs_write_ordinary_member(
        file: *mut c_void,
        at: u64,
        buf: *const u8,
        len: usize,
    ) -> isize;
    fn tidefs_sync_ordinary_member(file: *mut c_void) -> i32;
    fn tidefs_evict_ordinary_member(file: *mut c_void, at: u64, len: usize) -> i32;
    fn tidefs_commit_ordinary_sector(file: *mut c_void, at: u64, buf: *const u8, len: usize)
        -> i32;
}

// Only the diagnostic module includes these counters. The fixture admits
// one filesystem on one member and performs no concurrent member reads.
pub(crate) fn qa_now() -> i64 {
    // SAFETY: this monotonic clock has no caller preconditions.
    unsafe { kernel::bindings::ktime_get() }
}

// Only the diagnostic singleton fixture reads these totals. Its single
// mount has no concurrent verifier. None of these probes ship.
pub(crate) static QA_IMMUTABLE_DIGEST_NS: AtomicI64 = AtomicI64::new(0);
pub(crate) static QA_IMMUTABLE_DIGEST_CALLS: AtomicI64 = AtomicI64::new(0);
pub(crate) static QA_TRAILER_CHECK_NS: AtomicI64 = AtomicI64::new(0);
pub(crate) static QA_TRAILER_CHECK_CALLS: AtomicI64 = AtomicI64::new(0);

pub(crate) fn qa_cost() -> [i64; 4] {
    [&QA_IMMUTABLE_DIGEST_NS, &QA_IMMUTABLE_DIGEST_CALLS,
     &QA_TRAILER_CHECK_NS, &QA_TRAILER_CHECK_CALLS].map(|n| n.load(Relaxed))
}

pub(crate) struct Member {
    file: NonNull<c_void>,
    bytes: u64,
    qa_read_ns: AtomicI64,
    qa_read_calls: AtomicI64,
}

impl Drop for Member {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the restricted file reference.
        unsafe { tidefs_release_ordinary_member(self.file.as_ptr()) }
    }
}

impl Member {
    pub(crate) fn claim(fd: u32, write: bool) -> Result<Self> {
        let mut bytes = 0;
        // SAFETY: valid mutable out parameter; C performs the fd lookup in the caller.
        let file = from_err_ptr(unsafe { tidefs_claim_ordinary_member(fd, &mut bytes, write) })?;
        Ok(Self {
            file: NonNull::new(file).ok_or(code::EIO)?,
            bytes,
            qa_read_ns: AtomicI64::new(0),
            qa_read_calls: AtomicI64::new(0),
        })
    }

    /// The caller must pin a valid struct file for the duration of this call.
    pub(crate) unsafe fn claim_file(input: *mut c_void, write: bool) -> Result<Self> {
        let mut bytes = 0;
        // SAFETY: the C caller pins the original file and we supply a valid out parameter.
        let file = from_err_ptr(unsafe { tidefs_claim_ordinary_file(input, &mut bytes, write) })?;
        Ok(Self {
            file: NonNull::new(file).ok_or(code::EIO)?,
            bytes,
            qa_read_ns: AtomicI64::new(0),
            qa_read_calls: AtomicI64::new(0),
        })
    }

    pub(crate) fn qa_member_reads(&self) -> (i64, i64) {
        (self.qa_read_ns.load(Relaxed), self.qa_read_calls.load(Relaxed))
    }

    pub(crate) fn read_exact(&self, at: u64, out: &mut [u8]) -> Result<()> {
        if at
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(code::EIO);
        }
        let started = qa_now();
        // SAFETY: the live claim is borrowed; the checked slice may be filled once.
        let n = unsafe {
            tidefs_read_ordinary_member(self.file.as_ptr(), at, out.as_mut_ptr(), out.len())
        };
        self.qa_read_ns.fetch_add(qa_now() - started, Relaxed);
        self.qa_read_calls.fetch_add(1, Relaxed);
        if n != out.len() as isize {
            return Err(code::EIO);
        }
        Ok(())
    }

    /// The carrier serializes writes under its sole writable reservation.
    pub(crate) fn write_exact(&self, at: u64, buf: &[u8]) -> Result<()> {
        if at
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(code::EIO);
        }
        // SAFETY: the live exclusive claim borrows a bounded immutable slice.
        let n = unsafe {
            tidefs_write_ordinary_member(self.file.as_ptr(), at, buf.as_ptr(), buf.len())
        };
        if n != buf.len() as isize {
            return Err(code::EIO);
        }
        Ok(())
    }

    pub(crate) fn evict_readback(&self, at: u64, len: usize) -> Result<()> {
        if at
            .checked_add(len as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(code::EIO);
        }
        // SAFETY: the live exclusive claim owns the publication range.
        if unsafe { tidefs_evict_ordinary_member(self.file.as_ptr(), at, len) } != 0 {
            return Err(code::EIO);
        }
        Ok(())
    }

    pub(crate) fn commit_sector(&self, at: u64, bytes: &[u8]) -> Result<()> {
        // SAFETY: this live writable claim serializes lower I/O. C checks
        // that a whole logical sector fits the device and copies the input.
        if unsafe {
            tidefs_commit_ordinary_sector(self.file.as_ptr(), at, bytes.as_ptr(), bytes.len())
        } != 0
        {
            return Err(code::EIO);
        }
        Ok(())
    }

    pub(crate) fn sync(&self) -> Result<()> {
        // SAFETY: the claim survives the synchronous barrier.
        if unsafe { tidefs_sync_ordinary_member(self.file.as_ptr()) } != 0 {
            return Err(code::EIO);
        }
        Ok(())
    }
}

pub(crate) fn dirty() -> Error {
    Error::from_errno(-(kernel::bindings::EUCLEAN as i32))
}

pub(crate) fn unsupported() -> Error {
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

impl Member {
    #[inline(never)]
    pub(crate) fn clean_identity(&self, pool: &str) -> Result<(BlockStoreIdentity, u64, u64)> {
        let data_limit = self
            .bytes
            .checked_sub(POOL_LABEL_SIZE as u64)
            .ok_or(dirty())?;
        if data_limit <= raw_receipt_wire::DATA_START || self.bytes % 512 != 0 {
            return Err(dirty());
        }
        let mut scratch = KVVec::from_elem(0u8, 2 * LABEL_PREFIX, GFP_KERNEL)?;
        let (a, b) = scratch.as_mut_slice().split_at_mut(LABEL_PREFIX);
        self.read_exact(0, a)?;
        self.read_exact(data_limit, b)?;
        // Exact agreement includes extensions and prevents accepting either of
        // two different individually well-formed labels as clean export authority.
        if a != b {
            return Err(dirty());
        }
        let label = clean_label(a, self.bytes)?;
        if pool != label.pool_name_str() {
            pr_info!("ordinary member: requested Pool name does not match the held member\n");
            return Err(code::ENOENT);
        }
        let mut header = [0; raw_receipt_wire::FORMAT_HEADER_LEN as usize];
        self.read_exact(raw_receipt_wire::FORMAT_OFFSET, &mut header)?;
        let id = BlockStoreIdentity {
            pool_guid: label.pool_guid,
            device_guid: label.device_guid,
        };
        if raw_member_wire::decode(&header).map_err(|_| dirty())? != Some(id) {
            return Err(dirty());
        }
        let mut destroy = [0; 32];
        self.read_exact(raw_member_wire::DESTROY_INTENT_OFFSET, &mut destroy)?;
        if destroy != [0; 32] {
            return Err(dirty());
        }
        drop(scratch);
        Ok((id, label.topology_generation.max(1), data_limit))
    }

    pub(crate) fn byte_len(&self) -> u64 {
        self.bytes
    }

    // Borrowed only while the restricted file is pinned by this Member.
    pub(crate) fn as_raw(&self) -> *mut c_void {
        self.file.as_ptr()
    }
}
