// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{cell::RefCell, path::Path};
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{AttachedVolume, Error, MemberIdentity};
const BLOCK: usize = 4096;
/// One serialized queue. Each success follows the canonical root publication.
pub struct CanonicalVolumeBackend {
    volume: RefCell<AttachedVolume>,
    geometry: BlockDeviceGeometry,
    last: Option<u64>,
}
impl CanonicalVolumeBackend {
    pub fn open(
        path: &Path,
        pool: [u8; 16],
        member: [u8; 16],
        id: [u8; 16],
        minimum: u64,
        expected_digest: Option<[u8; 32]>,
    ) -> Result<Self, BackendError> {
        let (v, count) = AttachedVolume::open_admitted(
            path,
            MemberIdentity { pool, member },
            DatasetId(id),
            minimum,
            expected_digest,
            |bytes| {
                // The kernel uses signed byte offsets, and the ublk parameter
                // builder computes the whole capacity in host usize. Reject
                // either overflow before repairing roots or publishing takeover.
                let sectors = tidefs_local_member::linux_block_sectors(bytes);
                match (sectors, usize::try_from(bytes)) {
                    (Some(_), Ok(bytes)) => Ok(bytes / BLOCK),
                    _ => Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "capacity exceeds the host ublk address range",
                    )
                    .into()),
                }
            },
        )
        .map_err(map)?;
        Ok(Self {
            geometry: BlockDeviceGeometry {
                block_size_bytes: BLOCK,
                block_count: count,
                discard_granularity_blocks: 0,
                logical_sector_size: 4096,
                physical_sector_size: 4096,
                optimal_io_size: 4096,
                min_io_size: 4096,
                alignment_offset: 0,
            },
            volume: RefCell::new(v),
            last: None,
        })
    }
    fn offset(&self, start: usize, len: usize, size: usize) -> Result<u64, BackendError> {
        if size != BLOCK || len % BLOCK != 0 {
            return Err(BackendError::MisalignedRange);
        }
        if len > AttachedVolume::MAX_IO_BYTES
            || start
                .checked_add(len / BLOCK)
                .is_none_or(|end| end > self.geometry.block_count)
        {
            return Err(BackendError::OutOfBounds);
        }
        u64::try_from(start)
            .ok()
            .and_then(|n| n.checked_mul(BLOCK as u64))
            .ok_or(BackendError::OutOfBounds)
    }
}
fn map(e: Error) -> BackendError {
    match e {
        Error::NoSpace | Error::ProfileLimit => BackendError::NoSpace,
        Error::InvalidVolume => BackendError::OutOfBounds,
        Error::Io(e) => BackendError::Io(e),
        other => BackendError::Other(other.to_string()),
    }
}
// Request geometry has already been checked. Media verification and fencing
// failures are storage errors, not out-of-range client requests.
fn data_error(e: Error) -> BackendError {
    match e {
        Error::NoSpace | Error::ProfileLimit => BackendError::NoSpace,
        Error::ReadOnly => BackendError::ReadOnly,
        Error::Io(e) => BackendError::Io(e),
        other => BackendError::Io(std::io::Error::other(other)),
    }
}
impl BlockVolumeStorageBackend for CanonicalVolumeBackend {
    fn fresh_only_max_io(&self) -> Option<u32> {
        Some(AttachedVolume::MAX_IO_BYTES as u32)
    }
    fn geometry(&self) -> BlockDeviceGeometry {
        self.geometry
    }
    fn read_blocks(
        &self,
        start: usize,
        count: usize,
        size: usize,
    ) -> Result<BackendReadResult, BackendError> {
        let len = count.checked_mul(size).ok_or(BackendError::OutOfBounds)?;
        let off = self.offset(start, len, size)?;
        let bytes = self
            .volume
            .borrow_mut()
            .read(off, len)
            .map_err(data_error)?;
        Ok(BackendReadResult {
            payload: Some(bytes),
            completion_class: BlockVolumeCompletionClass::Completed,
        })
    }
    fn write_blocks(
        &mut self,
        start: usize,
        payload: &[u8],
        size: usize,
    ) -> Result<BackendWriteResult, BackendError> {
        let off = self.offset(start, payload.len(), size)?;
        self.volume
            .get_mut()
            .write(off, payload)
            .map_err(data_error)?;
        Ok(BackendWriteResult {
            completion_class: BlockVolumeCompletionClass::Completed,
        })
    }
    fn flush(&mut self) -> Result<(), BackendError> {
        self.last = None;
        let stamp = self.volume.get_mut().flush().map_err(map)?;
        self.last = Some(stamp.generation.get());
        Ok(())
    }
    fn last_committed_root(&self) -> Option<u64> {
        self.last
    }
    fn discard_blocks(&mut self, _: usize, _: usize, _: usize) -> Result<(), BackendError> {
        Err(BackendError::Io(std::io::Error::from_raw_os_error(
            libc::EOPNOTSUPP,
        )))
    }
    fn write_zeroes(
        &mut self,
        start: usize,
        count: usize,
        size: usize,
    ) -> Result<(), BackendError> {
        let len = count.checked_mul(size).ok_or(BackendError::OutOfBounds)?;
        self.offset(start, len, size)?;
        self.write_blocks(start, &vec![0; len], size)?;
        Ok(())
    }
}
