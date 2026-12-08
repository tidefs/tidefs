// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{AttachedVolume, Error, MemberIdentity, ReadOnlyVolume, RootExpectation};
const BLOCK: usize = 4096;
enum Volume {
    Reader(Box<ReadOnlyVolume>),
    Writer(Arc<Mutex<AttachedVolume>>),
}
/// One serialized queue, with either shared read custody or exclusive writer ownership.
pub struct CanonicalVolumeBackend {
    _reclaim: Option<tidefs_local_member::ReclaimWorker>,
    volume: Volume,
    geometry: BlockDeviceGeometry,
    writes_through: bool,
}
impl CanonicalVolumeBackend {
    pub fn open(
        path: &Path,
        pool: [u8; 16],
        member: [u8; 16],
        id: [u8; 16],
        expectation: RootExpectation,
    ) -> Result<Self, BackendError> {
        Self::open_with_pack(path, pool, member, id, expectation, None)
    }
    pub fn open_with_pack(
        path: &Path,
        pool: [u8; 16],
        member: [u8; 16],
        id: [u8; 16],
        expectation: RootExpectation,
        pack: Option<&Path>,
    ) -> Result<Self, BackendError> {
        let (v, count, worker) = AttachedVolume::open_scheduled_with_pack(
            path,
            MemberIdentity { pool, member },
            DatasetId(id),
            expectation,
            pack,
            block_count,
            Ok,
        )
        .map_err(map)?;
        let mut backend = Self::new(Volume::Writer(v), count);
        let writes_through = backend.writer()?.writes_through();
        backend.writes_through = writes_through;
        backend._reclaim = worker;
        Ok(backend)
    }
    pub fn open_read_only(
        path: &Path,
        pool: [u8; 16],
        member: [u8; 16],
        id: [u8; 16],
        expectation: RootExpectation,
    ) -> Result<Self, BackendError> {
        let v = ReadOnlyVolume::open(
            path,
            MemberIdentity { pool, member },
            DatasetId(id),
            expectation,
        )
        .map_err(map)?;
        let count = block_count(v.capacity()).map_err(map)?;
        Ok(Self::new(Volume::Reader(Box::new(v)), count))
    }

    #[cfg(target_os = "linux")]
    pub fn enable_read_cache(&mut self, directory: &Path) -> Result<(), BackendError> {
        match &mut self.volume {
            Volume::Reader(reader) => reader.enable_read_cache(directory).map_err(map),
            Volume::Writer(_) => Err(BackendError::ReadOnly),
        }
    }
    fn new(volume: Volume, count: usize) -> Self {
        Self {
            geometry: BlockDeviceGeometry {
                block_size_bytes: BLOCK,
                block_count: count,
                discard_granularity_blocks: usize::from(matches!(volume, Volume::Writer(_))),
                logical_sector_size: 4096,
                physical_sector_size: 4096,
                optimal_io_size: 4096,
                min_io_size: 4096,
                alignment_offset: 0,
            },
            volume,
            _reclaim: None,
            writes_through: false,
        }
    }
    fn writer(&self) -> Result<MutexGuard<'_, AttachedVolume>, BackendError> {
        match &self.volume {
            Volume::Writer(w) => w.lock().map_err(|_| data_error(Error::WriterFenced)),
            Volume::Reader(_) => Err(BackendError::ReadOnly),
        }
    }
    pub fn job_control(&self) -> Result<tidefs_local_member::NodeJobControl, BackendError> {
        match &self.volume {
            Volume::Writer(w) => Ok(AttachedVolume::job_control(w)),
            Volume::Reader(_) => Err(BackendError::ReadOnly),
        }
    }
    pub fn start_pack_service(
        &self,
        dir: Arc<tidefs_local_member::PackDirectory>,
        target: tidefs_local_member::PackTarget,
        follow: bool,
        mirror: Option<Arc<tidefs_local_member::S3Mirror>>,
    ) -> Result<tidefs_local_member::PackWorker, BackendError> {
        let Volume::Writer(owner) = &self.volume else {
            return Err(BackendError::ReadOnly);
        };
        tidefs_local_member::PackWorker::start_mirrored(owner, dir, target, follow, mirror)
            .map_err(map)
    }
    pub fn pack_read_counts(&self) -> Result<(u64, u64), BackendError> {
        Ok(self.writer()?.pack_read_counts())
    }
    pub fn remote_read_counts(&self) -> Result<(u64, u64), BackendError> {
        Ok(self.writer()?.remote_read_counts())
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
// Host ublk needs both a signed Linux byte offset and a host-sized byte
// capacity. For writers this runs under the lock before repair or takeover.
fn block_count(bytes: u64) -> Result<usize, Error> {
    match (
        tidefs_local_member::linux_block_sectors(bytes),
        usize::try_from(bytes),
    ) {
        (Some(_), Ok(bytes)) => Ok(bytes / BLOCK),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "capacity exceeds the host ublk address range",
        )
        .into()),
    }
}
fn map(e: Error) -> BackendError {
    match e {
        Error::NoSpace | Error::ProfileLimit => BackendError::NoSpace,
        Error::InvalidVolume => BackendError::OutOfBounds,
        error @ (Error::Io(_) | Error::RootCopyUnconfirmed { .. }) => {
            BackendError::Io(error.into_io())
        }
        other => BackendError::Other(other.to_string()),
    }
}
// Request geometry has already been checked. Media verification and fencing
// failures are storage errors, not out-of-range client requests.
fn data_error(e: Error) -> BackendError {
    match e {
        Error::NoSpace | Error::ProfileLimit => BackendError::NoSpace,
        Error::ReadOnly => BackendError::ReadOnly,
        other => BackendError::Io(other.into_io()),
    }
}
impl BlockVolumeStorageBackend for CanonicalVolumeBackend {
    fn is_read_only(&self) -> bool {
        matches!(self.volume, Volume::Reader(_))
    }
    fn writes_through(&self) -> bool {
        self.writes_through
    }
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
        let bytes = match &self.volume {
            Volume::Reader(r) => r.read(off, len),
            Volume::Writer(w) => AttachedVolume::read_shared(w, off, len),
        }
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
        self.writer()?
            .complete_block_write(off, payload)
            .map_err(data_error)?;
        Ok(BackendWriteResult {
            completion_class: BlockVolumeCompletionClass::Completed,
        })
    }
    fn flush(&mut self) -> Result<Option<u64>, BackendError> {
        include!("canonical_flush.inc")
    }
    fn discard_blocks(
        &mut self,
        start: usize,
        count: usize,
        size: usize,
    ) -> Result<(), BackendError> {
        if self.is_read_only() {
            return Err(BackendError::ReadOnly);
        }
        let len = count.checked_mul(size).ok_or(BackendError::OutOfBounds)?;
        let off = self.offset(start, len, size)?;
        self.writer()?.discard(off, len).map_err(data_error)?;
        Ok(())
    }
    fn write_zeroes(
        &mut self,
        start: usize,
        count: usize,
        size: usize,
    ) -> Result<(), BackendError> {
        if self.is_read_only() {
            return Err(BackendError::ReadOnly);
        }
        let len = count.checked_mul(size).ok_or(BackendError::OutOfBounds)?;
        let off = self.offset(start, len, size)?;
        self.writer()?.write_zeroes(off, len).map_err(data_error)?;
        Ok(())
    }
}
