// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_block_volume_adapter_core::{
    BlockVolumeCompletionClass, BlockVolumeFileImage, BlockVolumeRequestClass,
};

use crate::storage_backend::{BackendError, BlockDeviceGeometry, BlockVolumeStorageBackend};
use tidefs_block_volume_adapter_ublk_control_runtime::backend_receipt;
use tidefs_block_volume_adapter_ublk_control_runtime::completion_errno;
use tidefs_ublk_abi::{
    UblkSrvIoCmd, UblkSrvIoDesc, UBLK_IO_F_FAILFAST_DEV, UBLK_IO_F_FAILFAST_DRIVER,
    UBLK_IO_F_FAILFAST_TRANSPORT, UBLK_IO_F_FUA, UBLK_IO_F_META, UBLK_IO_F_NEED_REG_BUF,
    UBLK_IO_F_NOUNMAP, UBLK_IO_F_SWAP, UBLK_IO_OP_DISCARD, UBLK_IO_OP_FLUSH, UBLK_IO_OP_READ,
    UBLK_IO_OP_WRITE, UBLK_IO_OP_WRITE_SAME, UBLK_IO_OP_WRITE_ZEROES, UBLK_IO_RES_ABORT,
    UBLK_IO_RES_OK,
};

use crate::ublk_io_uring::UblkIoUringDispatcher;
use crate::{BarrierAuditLog, BarrierResult, BarrierType};

pub const BLOCK_VOLUME_UBLK_DATA_QUEUE_WORKER_GATE_OW_301Z: &str =
    "OW-301Z block-volume adapter ublk data-queue worker dispatches read/write/flush descriptors to the backing image and returns kernel-visible completion results";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataQueueWorkerError {
    UnsupportedOperation,
    UnsupportedWriteSame,
    UnsupportedZonedOperation,
    UnsupportedFlags,
    OutOfRange,
    SectorRangeNotBlockAligned,
    BlockSizeBelowLinuxSector,
    RangeOverflow,
    ZeroLengthDataOperation,
    MissingBufferAddress,
    RangeOnFlush,
    UnexpectedBufferAddress,
    PayloadBufferTooShort,
    BackingStoreError(i32),
    /// Write/flush/discard/write-zeroes refused on a read-only volume.
    ReadOnlyVolume,
}

impl From<crate::block_projection::Error> for DataQueueWorkerError {
    fn from(err: crate::block_projection::Error) -> Self {
        use crate::block_projection::Error as Projection;
        match err {
            Projection::BlockSizeBelowLinuxSector => Self::BlockSizeBelowLinuxSector,
            Projection::SectorRangeNotBlockAligned => Self::SectorRangeNotBlockAligned,
            Projection::ZeroLengthDataOperation => Self::ZeroLengthDataOperation,
            Projection::RangeOverflow => Self::RangeOverflow,
            Projection::OutOfRange => Self::OutOfRange,
        }
    }
}

impl DataQueueWorkerError {
    #[must_use]
    pub const fn linux_errno(self) -> i32 {
        match self {
            Self::UnsupportedOperation
            | Self::UnsupportedWriteSame
            | Self::UnsupportedZonedOperation => -95,
            Self::UnsupportedFlags => -22,
            Self::OutOfRange
            | Self::SectorRangeNotBlockAligned
            | Self::BlockSizeBelowLinuxSector
            | Self::RangeOverflow
            | Self::ZeroLengthDataOperation
            | Self::MissingBufferAddress
            | Self::RangeOnFlush
            | Self::UnexpectedBufferAddress
            | Self::PayloadBufferTooShort => -22,
            Self::BackingStoreError(errno) => completion_errno::signed(errno),
            Self::ReadOnlyVolume => -30,
        }
    }
}

#[derive(Debug)]
pub struct DataQueueWorker {
    pub queue_id: u16,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    pub flush_ops: u64,
    pub discard_ops: u64,
    pub write_zeroes_ops: u64,
    pub completed_ops: u64,
    pub error_ops: u64,
    pub unsupported_ops: u64,
    pub barrier_audit: BarrierAuditLog,
    geometry: BlockDeviceGeometry,
    max_queue_depth: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct DataQueueWorkerReport {
    pub queue_id: u16,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    pub flush_ops: u64,
    pub discard_ops: u64,
    pub write_zeroes_ops: u64,
    pub completed_ops: u64,
    pub error_ops: u64,
    pub unsupported_ops: u64,
    pub results: Vec<DataQueueWorkerResultEntry>,
}

#[derive(Clone, Debug)]
pub struct DataQueueWorkerResultEntry {
    pub tag: u16,
    pub request_class: BlockVolumeRequestClass,
    pub completion_class: BlockVolumeCompletionClass,
    pub io_cmd: UblkSrvIoCmd,
    pub byte_count: usize,
}

impl DataQueueWorker {
    /// Legitimate pass-through flags from the kernel block layer that ublk
    /// may set on I/O descriptors. All of these are acceptable and must
    /// not cause EINVAL rejection at the worker dispatch boundary.
    const ACCEPTABLE_RAW_FLAGS: u32 = UBLK_IO_F_FAILFAST_DEV
        | UBLK_IO_F_FAILFAST_TRANSPORT
        | UBLK_IO_F_FAILFAST_DRIVER
        | UBLK_IO_F_META
        | UBLK_IO_F_NEED_REG_BUF
        | UBLK_IO_F_NOUNMAP
        | UBLK_IO_F_SWAP;

    #[must_use]
    pub fn new(queue_id: u16, geometry: impl Into<BlockDeviceGeometry>) -> Self {
        Self {
            queue_id,
            bytes_read: 0,
            bytes_written: 0,
            read_ops: 0,
            write_ops: 0,
            flush_ops: 0,
            discard_ops: 0,
            write_zeroes_ops: 0,
            completed_ops: 0,
            error_ops: 0,
            unsupported_ops: 0,
            barrier_audit: BarrierAuditLog::new(),
            geometry: geometry.into(),
            max_queue_depth: None,
        }
    }

    #[allow(dead_code)]
    pub fn set_max_queue_depth(&mut self, max: Option<usize>) {
        self.max_queue_depth = max;
    }

    pub fn process_one(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        tag: u16,
        desc: &UblkSrvIoDesc,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        self.process_one_with_buffers(backend, tag, desc, None, None)
    }

    pub fn process_one_with_buffers(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        tag: u16,
        desc: &UblkSrvIoDesc,
        read_buffer: Option<&mut [u8]>,
        write_payload: Option<&[u8]>,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        let op = desc.op();
        let raw_flags = desc.op_flags & !0xff;

        // Reject mutating operations on read-only backends (EROFS).
        if backend.is_read_only() && op != UBLK_IO_OP_READ {
            self.error_ops += 1;
            return Err(DataQueueWorkerError::ReadOnlyVolume);
        }

        match op {
            UBLK_IO_OP_READ => self.dispatch_read(backend, tag, desc, None, |payload| {
                if let Some(buffer) = read_buffer {
                    let target = buffer.get_mut(..payload.len()).ok_or(DataQueueWorkerError::PayloadBufferTooShort)?;
                    target.copy_from_slice(payload);
                }
                Ok(())
            }),
            UBLK_IO_OP_WRITE => self.dispatch_write(backend, tag, desc, raw_flags, write_payload),
            UBLK_IO_OP_FLUSH => self.dispatch_flush(backend, tag, desc, raw_flags),
            UBLK_IO_OP_DISCARD => self.dispatch_discard(backend, tag, desc, raw_flags),
            UBLK_IO_OP_WRITE_ZEROES => self.dispatch_write_zeroes(backend, tag, desc, raw_flags),
            UBLK_IO_OP_WRITE_SAME => {
                self.unsupported_ops += 1;
                self.error_ops += 1;
                Err(DataQueueWorkerError::UnsupportedWriteSame)
            }
            _ if (10..=18).contains(&op) => {
                self.unsupported_ops += 1;
                self.error_ops += 1;
                Err(DataQueueWorkerError::UnsupportedZonedOperation)
            }
            _ => {
                self.unsupported_ops += 1;
                self.error_ops += 1;
                Err(DataQueueWorkerError::UnsupportedOperation)
            }
        }
    }

    pub fn process_one_io_uring(
        &mut self,
        dispatcher: &mut UblkIoUringDispatcher,
        tag: u16,
        desc: &UblkSrvIoDesc,
        read_buffer: Option<&mut [u8]>,
        write_payload: Option<&[u8]>,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        let op = desc.op();
        let raw_flags = desc.op_flags & !0xff;

        match op {
            UBLK_IO_OP_READ => {
                self.dispatch_read_io_uring(dispatcher, tag, desc, raw_flags, read_buffer)
            }
            UBLK_IO_OP_WRITE => {
                self.dispatch_write_io_uring(dispatcher, tag, desc, raw_flags, write_payload)
            }
            UBLK_IO_OP_FLUSH => self.dispatch_flush_io_uring(dispatcher, tag, desc, raw_flags),
            UBLK_IO_OP_DISCARD => self.dispatch_discard_io_uring(dispatcher, tag, desc, raw_flags),
            UBLK_IO_OP_WRITE_ZEROES => {
                self.dispatch_write_zeroes_io_uring(dispatcher, tag, desc, raw_flags)
            }
            _ => {
                self.unsupported_ops += 1;
                self.error_ops += 1;
                Err(DataQueueWorkerError::UnsupportedOperation)
            }
        }
    }

    fn dispatch_read_io_uring(
        &mut self,
        dispatcher: &mut UblkIoUringDispatcher,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
        read_buffer: Option<&mut [u8]>,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // Accept all kernel raw flags; flags are advisory hints.
        let _ = raw_flags;
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::Read,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        let offset = range.offset;
        let requested =
            backend_receipt::length(range.len).ok_or(DataQueueWorkerError::RangeOverflow)?;
        let byte_count = requested as usize;

        let buffer = read_buffer.ok_or(DataQueueWorkerError::MissingBufferAddress)?;
        if buffer.len() < byte_count {
            self.error_ops += 1;
            return Err(DataQueueWorkerError::PayloadBufferTooShort);
        }

        match dispatcher.read_at(offset, &mut buffer[..byte_count]) {
            Ok(n) => {
                let result = backend_receipt::count(range.len, n).ok_or_else(|| {
                    self.error_ops += 1;
                    DataQueueWorkerError::BackingStoreError(-libc::EIO)
                })?;
                self.bytes_read += n as u64;
                self.read_ops += 1;
                self.completed_ops += 1;
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::Read,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: n,
                })
            }
            Err(err) => {
                self.error_ops += 1;
                let errno = err.linux_errno();
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
        }
    }

    fn dispatch_write_io_uring(
        &mut self,
        dispatcher: &mut UblkIoUringDispatcher,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
        write_payload: Option<&[u8]>,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // Accept all kernel raw flags; FUA handled below for write durability.
        if desc.count_or_zones == 0 {
            use tidefs_block_volume_adapter_ublk_control_runtime::write_route::{route, Route};
            if !matches!(
                route(true, raw_flags & UBLK_IO_F_FUA != 0, desc.start_sector == 0),
                Route::Barrier
            ) {
                return Err(DataQueueWorkerError::ZeroLengthDataOperation);
            }
            return match dispatcher.flush_write_barrier() {
                Ok(()) => {
                    self.barrier_audit
                        .record(BarrierType::FuaWrite, BarrierResult::Completed);
                    self.write_ops += 1;
                    self.completed_ops += 1;
                    Ok(DataQueueWorkerResultEntry {
                        tag,
                        request_class: BlockVolumeRequestClass::Write,
                        completion_class: BlockVolumeCompletionClass::Completed,
                        io_cmd: UblkSrvIoCmd {
                            q_id: self.queue_id,
                            tag,
                            result: UBLK_IO_RES_OK,
                            addr_or_zone_append_lba: 0,
                        },
                        byte_count: 0,
                    })
                }
                Err(e) => {
                    self.error_ops += 1;
                    self.barrier_audit
                        .record(BarrierType::FuaWrite, BarrierResult::Failed);
                    Err(DataQueueWorkerError::BackingStoreError(e.linux_errno()))
                }
            };
        }
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::Write,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        let offset = range.offset;
        let requested =
            backend_receipt::length(range.len).ok_or(DataQueueWorkerError::RangeOverflow)?;
        let byte_count = requested as usize;

        let payload = write_payload.ok_or(DataQueueWorkerError::MissingBufferAddress)?;
        if payload.len() < byte_count {
            self.error_ops += 1;
            return Err(DataQueueWorkerError::PayloadBufferTooShort);
        }

        match dispatcher.write_at(offset, &payload[..byte_count]) {
            Ok(n) => {
                let result = backend_receipt::count(range.len, n).ok_or_else(|| {
                    self.error_ops += 1;
                    DataQueueWorkerError::BackingStoreError(-libc::EIO)
                })?;
                self.fua_io_uring(dispatcher, raw_flags)?;
                self.bytes_written += n as u64;
                self.write_ops += 1;
                self.completed_ops += 1;
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::Write,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: n,
                })
            }
            Err(err) => {
                self.error_ops += 1;
                let errno = err.linux_errno();
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
        }
    }

    fn fua_io_uring(
        &mut self,
        dispatcher: &mut UblkIoUringDispatcher,
        raw_flags: u32,
    ) -> Result<(), DataQueueWorkerError> {
        if raw_flags & UBLK_IO_F_FUA == 0 {
            return Ok(());
        }
        if let Err(e) = dispatcher.flush() {
            self.error_ops += 1;
            self.barrier_audit
                .record(BarrierType::FuaWrite, BarrierResult::Failed);
            return Err(DataQueueWorkerError::BackingStoreError(e.linux_errno()));
        }
        self.barrier_audit
            .record(BarrierType::FuaWrite, BarrierResult::Completed);
        Ok(())
    }

    fn dispatch_flush_io_uring(
        &mut self,
        dispatcher: &mut UblkIoUringDispatcher,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // Accept all kernel raw flags; flags are advisory hints.
        let _ = raw_flags;
        if let Err(error) = validate_flush_descriptor(desc) {
            self.error_ops += 1;
            return Err(error);
        }
        match dispatcher.flush() {
            Ok(()) => {
                self.flush_ops += 1;
                self.completed_ops += 1;
                self.barrier_audit
                    .record(BarrierType::Flush, BarrierResult::Completed);
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::Flush,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result: UBLK_IO_RES_OK,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: 0,
                })
            }
            Err(err) => {
                self.error_ops += 1;
                self.barrier_audit
                    .record(BarrierType::Flush, BarrierResult::Failed);
                let errno = err.linux_errno();
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
        }
    }

    fn dispatch_discard_io_uring(
        &mut self,
        dispatcher: &mut UblkIoUringDispatcher,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // Accept all kernel raw flags; flags are advisory hints.
        let _ = raw_flags;
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::Discard,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        let offset = range.offset;
        let byte_count = range.len;

        match dispatcher.discard_at(offset, byte_count) {
            Ok(()) => {
                self.discard_ops += 1;
                self.completed_ops += 1;
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::Discard,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result: UBLK_IO_RES_OK,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: 0,
                })
            }
            Err(err) => {
                self.error_ops += 1;
                let errno = err.linux_errno();
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
        }
    }

    fn dispatch_write_zeroes_io_uring(
        &mut self,
        dispatcher: &mut UblkIoUringDispatcher,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::WriteZeroes,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        let offset = range.offset;
        let byte_count = range.len;

        match dispatcher.write_zeroes_at(offset, byte_count) {
            Ok(()) => {
                self.fua_io_uring(dispatcher, raw_flags)?;
                self.write_zeroes_ops += 1;
                self.completed_ops += 1;
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::WriteZeroes,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result: UBLK_IO_RES_OK,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: 0,
                })
            }
            Err(err) => {
                self.error_ops += 1;
                let errno = err.linux_errno();
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
        }
    }

    pub(super) fn dispatch_read(
        &mut self,
        backend: &dyn BlockVolumeStorageBackend,
        tag: u16,
        desc: &UblkSrvIoDesc,
        kernel_limit: Option<u32>,
        deliver: impl FnOnce(&[u8]) -> Result<(), DataQueueWorkerError>,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // READ flags are advisory. Validate the live kernel range before
        // asking the backend, just as when reserving a queue scratch slice.
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) if kernel_limit.is_none() => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::Read,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        if kernel_limit.is_some_and(|limit| range.len > u64::from(limit)) {
            return Err(DataQueueWorkerError::PayloadBufferTooShort);
        }
        let requested =
            backend_receipt::length(range.len).ok_or(DataQueueWorkerError::RangeOverflow)?;
        let byte_count = requested as usize;
        match backend.read_blocks(
            range.start_block,
            range.block_count,
            self.geometry.block_size_bytes,
        ) {
            Ok(result) => {
                if result.completion_class != BlockVolumeCompletionClass::Completed {
                    self.error_ops += 1;
                    return Ok(DataQueueWorkerResultEntry {
                        tag,
                        request_class: BlockVolumeRequestClass::Read,
                        completion_class: result.completion_class,
                        io_cmd: self.refusal_io_cmd(tag, &result.completion_class),
                        byte_count: 0,
                    });
                }
                if let Some(payload) = result.payload {
                    let result =
                        backend_receipt::count(range.len, payload.len()).ok_or_else(|| {
                            self.error_ops += 1;
                            DataQueueWorkerError::BackingStoreError(-libc::EIO)
                        })?;
                    // The payload owns any hosted debit until this
                    // synchronous delivery returns, even on a short copy.
                    if let Err(error) = deliver(&payload) {
                        self.error_ops += 1;
                        return Err(error);
                    }
                    self.bytes_read += byte_count as u64;
                    self.read_ops += 1;
                    self.completed_ops += 1;
                    Ok(DataQueueWorkerResultEntry {
                        tag,
                        request_class: BlockVolumeRequestClass::Read,
                        completion_class: BlockVolumeCompletionClass::Completed,
                        io_cmd: UblkSrvIoCmd {
                            q_id: self.queue_id,
                            tag,
                            result,
                            addr_or_zone_append_lba: 0,
                        },
                        byte_count,
                    })
                } else {
                    self.error_ops += 1;
                    Err(DataQueueWorkerError::BackingStoreError(-libc::EIO))
                }
            }
            Err(BackendError::Io(e)) => {
                self.error_ops += 1;
                let errno = completion_errno::raw(e.raw_os_error());
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
            Err(BackendError::NoSpace) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::BackingStoreError(-libc::ENOSPC))
            }
            Err(BackendError::ReadOnly) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::ReadOnlyVolume)
            }
            Err(_) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::OutOfRange)
            }
        }
    }

    fn dispatch_write(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
        write_payload: Option<&[u8]>,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // Accept all kernel raw flags; FUA handled below for write durability.
        use tidefs_block_volume_adapter_ublk_control_runtime::write_route::{route, Route};
        match route(
            desc.count_or_zones == 0,
            raw_flags & UBLK_IO_F_FUA != 0,
            desc.start_sector == 0,
        ) {
            Route::Invalid => return Err(DataQueueWorkerError::ZeroLengthDataOperation),
            Route::Ordinary if desc.count_or_zones == 0 => {
                return Err(DataQueueWorkerError::ZeroLengthDataOperation)
            }
            Route::Ordinary => {}
            Route::Barrier => {
                self.flush_barrier(backend, BarrierType::FuaWrite)?;
                self.write_ops += 1;
                self.completed_ops += 1;
                return Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::Write,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result: UBLK_IO_RES_OK,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: 0,
                });
            }
        }
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::Write,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        let requested =
            backend_receipt::length(range.len).ok_or(DataQueueWorkerError::RangeOverflow)?;
        let byte_count = requested as usize;
        let payload = match write_payload {
            Some(payload) => {
                if payload.len() < byte_count {
                    self.error_ops += 1;
                    return Err(DataQueueWorkerError::PayloadBufferTooShort);
                }
                &payload[..byte_count]
            }
            None => {
                self.error_ops += 1;
                return Err(DataQueueWorkerError::MissingBufferAddress);
            }
        };
        match backend.write_blocks(range.start_block, payload, self.geometry.block_size_bytes) {
            Ok(result) => {
                if result.completion_class != BlockVolumeCompletionClass::Completed {
                    self.error_ops += 1;
                    return Ok(DataQueueWorkerResultEntry {
                        tag,
                        request_class: BlockVolumeRequestClass::Write,
                        completion_class: result.completion_class,
                        io_cmd: self.refusal_io_cmd(tag, &result.completion_class),
                        byte_count: 0,
                    });
                }
                if raw_flags & UBLK_IO_F_FUA != 0 {
                    self.flush_barrier(backend, BarrierType::FuaWrite)?;
                }
                self.bytes_written += byte_count as u64;
                self.write_ops += 1;
                self.completed_ops += 1;
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::Write,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result: requested,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count,
                })
            }
            Err(BackendError::Io(e)) => {
                self.error_ops += 1;
                let errno = completion_errno::raw(e.raw_os_error());
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
            Err(BackendError::NoSpace) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::BackingStoreError(-libc::ENOSPC))
            }
            Err(BackendError::ReadOnly) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::ReadOnlyVolume)
            }
            Err(_) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::OutOfRange)
            }
        }
    }

    fn dispatch_flush(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // Accept all kernel raw flags; flags are advisory hints.
        let _ = raw_flags;
        if let Err(error) = validate_flush_descriptor(desc) {
            self.error_ops += 1;
            return Err(error);
        }
        self.flush_barrier(backend, BarrierType::Flush)?;
        self.flush_ops += 1;
        self.completed_ops += 1;
        Ok(DataQueueWorkerResultEntry {
            tag,
            request_class: BlockVolumeRequestClass::Flush,
            completion_class: BlockVolumeCompletionClass::Completed,
            io_cmd: UblkSrvIoCmd {
                q_id: self.queue_id,
                tag,
                result: UBLK_IO_RES_OK,
                addr_or_zone_append_lba: 0,
            },
            byte_count: 0,
        })
    }

    fn flush_barrier(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        kind: BarrierType,
    ) -> Result<(), DataQueueWorkerError> {
        match backend.flush() {
            Ok(root) => {
                self.barrier_audit
                    .record_with_root(kind, BarrierResult::Completed, root);
                Ok(())
            }
            Err(error) => {
                self.error_ops += 1;
                self.barrier_audit.record(kind, BarrierResult::Failed);
                Err(match error {
                    BackendError::Io(e) => DataQueueWorkerError::BackingStoreError(
                        completion_errno::raw(e.raw_os_error()),
                    ),
                    BackendError::NoSpace => DataQueueWorkerError::BackingStoreError(-libc::ENOSPC),
                    BackendError::ReadOnly => DataQueueWorkerError::ReadOnlyVolume,
                    _ => DataQueueWorkerError::BackingStoreError(-libc::EIO),
                })
            }
        }
    }

    fn dispatch_discard(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        // Accept all kernel raw flags; flags are advisory hints.
        let _ = raw_flags;
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::Discard,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        match backend.discard_blocks(
            range.start_block,
            range.block_count,
            self.geometry.block_size_bytes,
        ) {
            Ok(()) => {
                self.discard_ops += 1;
                self.completed_ops += 1;
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::Discard,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result: UBLK_IO_RES_OK,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: 0,
                })
            }
            Err(BackendError::Io(e)) => {
                self.error_ops += 1;
                let errno = completion_errno::raw(e.raw_os_error());
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
            Err(BackendError::NoSpace) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::BackingStoreError(-libc::ENOSPC))
            }
            Err(_) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::OutOfRange)
            }
        }
    }

    fn dispatch_write_zeroes(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        tag: u16,
        desc: &UblkSrvIoDesc,
        raw_flags: u32,
    ) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
        let range = match self.project_range(desc) {
            Ok(range) => range,
            Err(DataQueueWorkerError::OutOfRange) => {
                return Ok(self.refused_entry(
                    tag,
                    BlockVolumeRequestClass::WriteZeroes,
                    BlockVolumeCompletionClass::RefusedOutOfBounds,
                ));
            }
            Err(err) => return Err(err),
        };
        let size = self.geometry.block_size_bytes;
        let zero = if raw_flags & UBLK_IO_F_NOUNMAP != 0 {
            backend.write_zeroes_no_unmap(range.start_block, range.block_count, size)
        } else {
            backend.write_zeroes(range.start_block, range.block_count, size)
        };
        match zero {
            Ok(()) => {
                if raw_flags & UBLK_IO_F_FUA != 0 {
                    self.flush_barrier(backend, BarrierType::FuaWrite)?;
                }
                self.write_zeroes_ops += 1;
                self.completed_ops += 1;
                Ok(DataQueueWorkerResultEntry {
                    tag,
                    request_class: BlockVolumeRequestClass::WriteZeroes,
                    completion_class: BlockVolumeCompletionClass::Completed,
                    io_cmd: UblkSrvIoCmd {
                        q_id: self.queue_id,
                        tag,
                        result: UBLK_IO_RES_OK,
                        addr_or_zone_append_lba: 0,
                    },
                    byte_count: 0,
                })
            }
            Err(BackendError::Io(e)) => {
                self.error_ops += 1;
                let errno = completion_errno::raw(e.raw_os_error());
                Err(DataQueueWorkerError::BackingStoreError(errno))
            }
            Err(BackendError::NoSpace) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::BackingStoreError(-libc::ENOSPC))
            }
            Err(_) => {
                self.error_ops += 1;
                Err(DataQueueWorkerError::OutOfRange)
            }
        }
    }

    fn project_range(
        &self,
        desc: &UblkSrvIoDesc,
    ) -> Result<crate::block_projection::Span, DataQueueWorkerError> {
        crate::block_projection::project(
            self.geometry.block_size_bytes,
            self.geometry.block_count,
            desc.start_sector,
            desc.count_or_zones,
        )
        .map_err(Into::into)
    }

    /// Bytes to stage for a kernel read/write, before allocating or doing user copy.
    pub(super) fn transfer_buffer_len(
        &self,
        desc: &UblkSrvIoDesc,
        limit: u32,
    ) -> Result<usize, DataQueueWorkerError> {
        // A zero-length write needs no user copy. Dispatch validates its barrier flags.
        if desc.op() == UBLK_IO_OP_WRITE && desc.count_or_zones == 0 {
            return Ok(0);
        }
        let len = self.project_range(desc)?.len;
        if len > u64::from(limit) {
            return Err(DataQueueWorkerError::PayloadBufferTooShort);
        }
        backend_receipt::length(len)
            .map(|n| n as usize)
            .ok_or(DataQueueWorkerError::RangeOverflow)
    }

    fn refusal_io_cmd(
        &self,
        tag: u16,
        completion_class: &BlockVolumeCompletionClass,
    ) -> UblkSrvIoCmd {
        let result = match completion_class {
            BlockVolumeCompletionClass::RefusedOutOfBounds => -22,
            BlockVolumeCompletionClass::RefusedMisalignedRange => -22,
            BlockVolumeCompletionClass::RefusedDiscardUnsupported => -95,
            BlockVolumeCompletionClass::RefusedBackpressure => -11,
            BlockVolumeCompletionClass::RefusedExportFenced => UBLK_IO_RES_ABORT,
            BlockVolumeCompletionClass::RefusedUnadmittedContext => -2,
            BlockVolumeCompletionClass::RefusedPayloadMismatch => -22,
            BlockVolumeCompletionClass::Completed => UBLK_IO_RES_OK,
        };
        UblkSrvIoCmd {
            q_id: self.queue_id,
            tag,
            result,
            addr_or_zone_append_lba: 0,
        }
    }

    fn refused_entry(
        &mut self,
        tag: u16,
        request_class: BlockVolumeRequestClass,
        completion_class: BlockVolumeCompletionClass,
    ) -> DataQueueWorkerResultEntry {
        self.error_ops += 1;
        DataQueueWorkerResultEntry {
            tag,
            request_class,
            completion_class,
            io_cmd: self.refusal_io_cmd(tag, &completion_class),
            byte_count: 0,
        }
    }

    pub fn run_bounded(
        &mut self,
        backend: &mut dyn BlockVolumeStorageBackend,
        descriptors: &[(u16, UblkSrvIoDesc)],
    ) -> DataQueueWorkerReport {
        let limit = self.max_queue_depth.unwrap_or(descriptors.len());
        let mut results = Vec::with_capacity(descriptors.len());
        for &(tag, ref desc) in descriptors.iter().take(limit) {
            match self.process_one(backend, tag, desc) {
                Ok(entry) => results.push(entry),
                Err(err) => {
                    let request_class = match desc.op() {
                        UBLK_IO_OP_WRITE => BlockVolumeRequestClass::Write,
                        UBLK_IO_OP_FLUSH => BlockVolumeRequestClass::Flush,
                        UBLK_IO_OP_DISCARD => BlockVolumeRequestClass::Discard,
                        UBLK_IO_OP_WRITE_ZEROES => BlockVolumeRequestClass::WriteZeroes,
                        _ => BlockVolumeRequestClass::Read,
                    };
                    results.push(DataQueueWorkerResultEntry {
                        tag,
                        request_class,
                        completion_class: BlockVolumeCompletionClass::RefusedUnadmittedContext,
                        io_cmd: UblkSrvIoCmd {
                            q_id: self.queue_id,
                            tag,
                            result: err.linux_errno(),
                            addr_or_zone_append_lba: 0,
                        },
                        byte_count: 0,
                    });
                }
            }
        }
        // Refuse descriptors beyond the configured queue depth with backpressure
        for &(tag, _) in descriptors.iter().skip(limit) {
            self.error_ops += 1;
            results.push(DataQueueWorkerResultEntry {
                tag,
                request_class: BlockVolumeRequestClass::Read,
                completion_class: BlockVolumeCompletionClass::RefusedBackpressure,
                io_cmd: UblkSrvIoCmd {
                    q_id: self.queue_id,
                    tag,
                    result: -(libc::ENOSPC),
                    addr_or_zone_append_lba: 0,
                },
                byte_count: 0,
            });
        }
        self.report(results)
    }

    fn report(&self, results: Vec<DataQueueWorkerResultEntry>) -> DataQueueWorkerReport {
        DataQueueWorkerReport {
            queue_id: self.queue_id,
            bytes_read: self.bytes_read,
            bytes_written: self.bytes_written,
            read_ops: self.read_ops,
            write_ops: self.write_ops,
            flush_ops: self.flush_ops,
            discard_ops: self.discard_ops,
            write_zeroes_ops: self.write_zeroes_ops,
            completed_ops: self.completed_ops,
            error_ops: self.error_ops,
            unsupported_ops: self.unsupported_ops,
            results,
        }
    }
}

fn validate_flush_descriptor(desc: &UblkSrvIoDesc) -> Result<(), DataQueueWorkerError> {
    use tidefs_block_volume_adapter_ublk_control_runtime::flush_descriptor::{validate, Error};
    validate(desc.start_sector, desc.count_or_zones, desc.addr).map_err(|why| match why {
        Error::Range => DataQueueWorkerError::RangeOnFlush,
        Error::BufferAddress => DataQueueWorkerError::UnexpectedBufferAddress,
    })
}

fn data_queue_worker_smoke_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|idx| (idx as u8).wrapping_mul(37).wrapping_add(11))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::os::fd::AsFd;
    use tidefs_block_volume_adapter_core::{
        BlockVolumeCompletionClass, BlockVolumeGeometryRecord, BlockVolumeId,
    };
    use tidefs_ublk_abi::UBLK_IO_F_FUA;

    fn test_geometry() -> BlockVolumeGeometryRecord {
        BlockVolumeGeometryRecord::new(BlockVolumeId::new(301_100), 4096, 1024, 1)
    }

    fn test_image() -> (tempfile::TempDir, BlockVolumeFileImage) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.img");
        let image =
            BlockVolumeFileImage::create_zeroed(&path, test_geometry()).expect("create image");
        (dir, image)
    }

    struct RawErrBackend {
        geometry: BlockVolumeGeometryRecord,
        errno: i32,
        permit_write: bool,
        writes: usize,
        barriers: usize,
    }

    impl RawErrBackend {
        fn new(errno: i32) -> Self {
            Self {
                geometry: test_geometry(),
                errno,
                permit_write: false,
                writes: 0,
                barriers: 0,
            }
        }

        fn raw_error(&self) -> io::Error {
            io::Error::from_raw_os_error(self.errno)
        }
    }

    impl BlockVolumeStorageBackend for RawErrBackend {
        fn read_blocks(
            &self,
            _start_block: usize,
            _block_count: usize,
            _block_size_bytes: usize,
        ) -> Result<crate::storage_backend::BackendReadResult, crate::storage_backend::BackendError>
        {
            Err(crate::storage_backend::BackendError::Io(self.raw_error()))
        }

        fn write_blocks(
            &mut self,
            _start_block: usize,
            _payload: &[u8],
            _block_size_bytes: usize,
        ) -> Result<crate::storage_backend::BackendWriteResult, crate::storage_backend::BackendError>
        {
            self.writes += 1;
            if self.permit_write {
                return Ok(crate::storage_backend::BackendWriteResult {
                    completion_class: BlockVolumeCompletionClass::Completed,
                });
            }
            Err(crate::storage_backend::BackendError::Io(self.raw_error()))
        }

        fn flush(&mut self) -> Result<Option<u64>, crate::storage_backend::BackendError> {
            self.barriers += 1;
            Err(crate::storage_backend::BackendError::Io(self.raw_error()))
        }

        fn discard_blocks(
            &mut self,
            _start_block: usize,
            _block_count: usize,
            _block_size_bytes: usize,
        ) -> Result<(), crate::storage_backend::BackendError> {
            Err(crate::storage_backend::BackendError::Io(self.raw_error()))
        }

        fn write_zeroes(
            &mut self,
            _start_block: usize,
            _block_count: usize,
            _block_size_bytes: usize,
        ) -> Result<(), crate::storage_backend::BackendError> {
            if self.permit_write {
                return Ok(());
            }
            Err(crate::storage_backend::BackendError::Io(self.raw_error()))
        }

        fn geometry(&self) -> BlockDeviceGeometry {
            self.geometry.into()
        }
    }

    fn io_desc(
        op: u8,
        raw_flags: u32,
        start_sector: u64,
        count_or_zones: u32,
        addr: u64,
    ) -> UblkSrvIoDesc {
        UblkSrvIoDesc {
            op_flags: u32::from(op) | raw_flags,
            count_or_zones,
            start_sector,
            addr,
        }
    }

    const DEMO_BUFFER_ADDR: u64 = 0x1000_0000;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn local_volume_delivery_holds_scratch_until_the_worker_transfer_returns() {
        use crate::storage_backend::{PoolRuntime, PoolVolumeBackend, StandalonePoolRuntime};
        use rustix::fs::{flock, FlockOperation};
        use std::sync::Arc;
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};

        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("member.img");
        std::fs::File::create(&image).unwrap().set_len(64 << 20).unwrap();
        let mut pool = PoolRuntime::open_block_devices(
            dir.path(), &[image], "trial", PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        pool.create_volume("vol", DatasetId::from_bytes([61; 16]), 4 << 20, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let claim = std::fs::File::create(dir.path().join("host-claim")).unwrap();
        flock(&claim, FlockOperation::LockShared).unwrap();
        pool.pool().admit_fixture_host(claim).unwrap();
        let runtime = Arc::new(StandalonePoolRuntime::new(pool));
        let host = runtime.join_host_io(true).unwrap().unwrap();
        let mut backend = PoolVolumeBackend::open_shared(runtime.clone(), "vol", false).unwrap();
        let ports = host.activity().find(|&(lane, ..)| lane == "read").unwrap().1 as u64;
        let scratch = (16 + 4 * ports) << 20;
        let before = host.read_terminals().0;
        let mut worker = DataQueueWorker::new(0, test_geometry());
        let desc = io_desc(UBLK_IO_OP_READ, 0, 0, 8, DEMO_BUFFER_ADDR);

        // Neither the mapless result nor the accepted overwrite needs
        // another owner turn when supplying the already-private bytes.
        for (byte, short) in [(0, false), (0x4d, true)] {
            if byte != 0 { backend.write_blocks(0, &[byte; 4096], 4096).unwrap(); }
            let guard = runtime.lock().unwrap();
            let result = worker.dispatch_read(&backend, 0, &desc, Some(4096), |payload| {
                assert_eq!(payload, &[byte; 4096]);
                assert!(host.reserve_read_scratch(scratch).is_none(), "the result must still be paid during transfer");
                if short { Err(DataQueueWorkerError::BackingStoreError(-libc::EIO)) } else { Ok(()) }
            });
            if short {
                assert!(matches!(result, Err(DataQueueWorkerError::BackingStoreError(errno)) if errno == -libc::EIO));
            } else {
                let entry = result.unwrap();
                assert_eq!(entry.io_cmd.result, 4096);
                assert_eq!(entry.byte_count, 4096);
            }
            assert!(host.reserve_read_scratch(scratch).is_some(), "terminal releases the delivery charge");
            drop(guard);
        }
        assert_eq!(worker.completed_ops, 1);
        assert_eq!(worker.error_ops, 1);
        assert_eq!(host.read_terminals().0, before);
        backend.flush().unwrap();
        drop(backend);
        runtime.retire_host_io().unwrap();
    }

    #[test]
    fn worker_new_has_zero_counters() {
        let worker = DataQueueWorker::new(0, test_geometry());
        assert_eq!(worker.queue_id, 0);
        assert_eq!(worker.bytes_read, 0);
        assert_eq!(worker.bytes_written, 0);
        assert_eq!(worker.read_ops, 0);
        assert_eq!(worker.write_ops, 0);
        assert_eq!(worker.flush_ops, 0);
        assert_eq!(worker.completed_ops, 0);
        assert_eq!(worker.error_ops, 0);
    }

    #[test]
    fn worker_gate_constant_is_stable() {
        assert_eq!(
            BLOCK_VOLUME_UBLK_DATA_QUEUE_WORKER_GATE_OW_301Z,
            "OW-301Z block-volume adapter ublk data-queue worker dispatches read/write/flush descriptors to the backing image and returns kernel-visible completion results"
        );
    }

    #[test]
    fn worker_rejects_unsupported_operation_codes() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker.process_one(&mut image, 0, &io_desc(0xff, 0, 0, 8, DEMO_BUFFER_ADDR));
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            DataQueueWorkerError::UnsupportedOperation
        );
        assert_eq!(worker.unsupported_ops, 1);
        assert_eq!(worker.error_ops, 1);
    }

    #[test]
    fn worker_refuses_sub_block_sector_ranges() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker.process_one(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_READ, 0, 1, 1, DEMO_BUFFER_ADDR),
        );

        assert_eq!(
            result.unwrap_err(),
            DataQueueWorkerError::SectorRangeNotBlockAligned
        );
    }

    #[test]
    fn worker_rejects_write_same() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker.process_one(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_WRITE_SAME, 0, 0, 8, DEMO_BUFFER_ADDR),
        );
        assert_eq!(
            result.unwrap_err(),
            DataQueueWorkerError::UnsupportedWriteSame
        );
    }

    #[test]
    fn worker_rejects_zoned_operations() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        for op in &[10u8, 11, 12, 13, 14, 15, 18] {
            let result =
                worker.process_one(&mut image, 0, &io_desc(*op, 0, 0, 8, DEMO_BUFFER_ADDR));
            assert_eq!(
                result.unwrap_err(),
                DataQueueWorkerError::UnsupportedZonedOperation
            );
        }
    }

    #[test]
    fn worker_projects_sectors_to_exact_blocks_without_rounding() {
        // Independent byte enumeration: match a request against every nonempty
        // contiguous block interval, rather than repeating division or modulo.
        for size in [512, 1024, 1536, 4096] {
            let mut g: BlockDeviceGeometry = test_geometry().into();
            g.block_size_bytes = size;
            g.block_count = 5;
            let w = DataQueueWorker::new(0, g);
            for start in 0u64..=42 {
                for count in 0u32..=42 {
                    let expected =
                        (0..5)
                            .flat_map(|a| (1..=5 - a).map(move |n| (a, n)))
                            .find(|&(a, n)| {
                                a * size == start as usize * 512 && n * size == count as usize * 512
                            });
                    let desc = io_desc(UBLK_IO_OP_READ, 0, start, count, 0);
                    let observed = w
                        .project_range(&desc)
                        .ok()
                        .map(|r| (r.start_block, r.block_count, r.offset, r.len));
                    assert_eq!(
                        observed,
                        expected.map(|(a, n)| (a, n, start * 512, u64::from(count) * 512)),
                        "{size}B blocks: sector {start}+{count}"
                    );
                }
            }
        }
    }

    #[test]
    fn geometry_overflow_never_reaches_backend_or_changes_destination() {
        let mut g: BlockDeviceGeometry = test_geometry().into();
        g.block_count = usize::MAX;
        let mut w = DataQueueWorker::new(0, g);
        let mut b = RawErrBackend::new(libc::EREMOTEIO);
        let mut data = [0x88; 4096];
        let d = io_desc(UBLK_IO_OP_READ, 0, (1u64 << 54) - 8, 8, 0);
        assert_eq!(
            w.process_one_with_buffers(&mut b, 0, &d, Some(&mut data), None)
                .unwrap_err(),
            DataQueueWorkerError::RangeOverflow
        );
        assert_eq!(data, [0x88; 4096]);
        assert_eq!(w.completed_ops, 0);
        for (size, err) in [
            (0, DataQueueWorkerError::BlockSizeBelowLinuxSector),
            (511, DataQueueWorkerError::BlockSizeBelowLinuxSector),
            (513, DataQueueWorkerError::SectorRangeNotBlockAligned),
        ] {
            g.block_size_bytes = size;
            let w = DataQueueWorker::new(0, g);
            assert_eq!(
                w.project_range(&io_desc(UBLK_IO_OP_READ, 0, 0, 8, 0))
                    .unwrap_err(),
                err
            );
        }
    }

    #[test]
    fn user_copy_size_is_exact_and_bounded_before_allocation() {
        let w = DataQueueWorker::new(0, test_geometry());
        let read = io_desc(UBLK_IO_OP_READ, 0, 0, 8, 0);
        assert_eq!(w.transfer_buffer_len(&read, 4096), Ok(4096));
        assert_eq!(
            w.transfer_buffer_len(&read, 4095),
            Err(DataQueueWorkerError::PayloadBufferTooShort)
        );
        let partial = io_desc(UBLK_IO_OP_WRITE, 0, 0, 7, 0);
        assert_eq!(
            w.transfer_buffer_len(&partial, 4096),
            Err(DataQueueWorkerError::SectorRangeNotBlockAligned)
        );
        let empty = io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 0, 0);
        assert_eq!(w.transfer_buffer_len(&empty, 0), Ok(0));
    }

    #[test]
    fn worker_read_returns_completed_with_zeroes_from_new_image() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker
            .process_one(
                &mut image,
                1,
                &io_desc(UBLK_IO_OP_READ, 0, 0, 8, DEMO_BUFFER_ADDR),
            )
            .expect("read should succeed");
        assert_eq!(result.request_class, BlockVolumeRequestClass::Read);
        assert_eq!(
            result.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(result.io_cmd.result, 4096);
        assert_eq!(result.io_cmd.tag, 1);
        assert_eq!(result.byte_count, 4096);
        assert_eq!(worker.bytes_read, 4096);
        assert_eq!(worker.read_ops, 1);
        assert_eq!(worker.completed_ops, 1);
        assert_eq!(worker.error_ops, 0);
    }

    #[test]
    fn worker_read_accepts_zero_addr_for_user_copy() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        // addr=0 is legitimate with USER_COPY data-path mode.
        // The legacy EINVAL at sector 0 was caused by rejecting
        // addr==0 descriptors that are valid in the fd-backed
        // data queue direction (#6369).
        let result = worker.process_one(&mut image, 0, &io_desc(UBLK_IO_OP_READ, 0, 0, 8, 0));
        assert!(result.is_ok());
        let entry = result.unwrap();
        assert_eq!(
            entry.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(entry.byte_count, 4096);
    }

    #[test]
    fn worker_read_rejects_out_of_range() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker.process_one(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_READ, 0, 8192, 8, DEMO_BUFFER_ADDR),
        );
        // out of range => refusal via image, not our error
        assert!(result.is_ok());
        let entry = result.unwrap();
        assert_eq!(
            entry.completion_class,
            BlockVolumeCompletionClass::RefusedOutOfBounds
        );
        assert_eq!(entry.io_cmd.result, -22);
        assert_eq!(worker.error_ops, 1);
    }

    #[test]
    fn worker_read_refuses_misaligned_range() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        // Sector 1 count 8 crosses a 4 KiB block boundary and cannot be
        // represented as one atomic Pool-volume operation.
        let result = worker.process_one(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_READ, 0, 1, 8, DEMO_BUFFER_ADDR),
        );
        assert_eq!(
            result.unwrap_err(),
            DataQueueWorkerError::SectorRangeNotBlockAligned
        );
    }

    #[test]
    fn worker_read_accepts_any_raw_flags_as_advisory() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        // All raw flags are now accepted as advisory hints; no rejection.
        let result = worker.process_one(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_READ, 1 << 17, 0, 8, DEMO_BUFFER_ADDR),
        );
        assert!(
            result.is_ok(),
            "raw flags now accepted, got {:?}",
            result.err()
        );
        let entry = result.unwrap();
        assert_eq!(
            entry.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert!(entry.byte_count > 0);
    }

    #[test]
    fn worker_write_succeeds_and_updates_counters() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let write_payload = vec![0xAB; 4096];
        let result = worker
            .process_one_with_buffers(
                &mut image,
                3,
                &io_desc(UBLK_IO_OP_WRITE, 0, 0, 8, DEMO_BUFFER_ADDR),
                None,
                Some(&write_payload),
            )
            .expect("write should succeed");
        assert_eq!(result.request_class, BlockVolumeRequestClass::Write);
        assert_eq!(
            result.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(result.io_cmd.result, 4096);
        assert_eq!(result.byte_count, 4096);
        assert_eq!(worker.bytes_written, 4096);
        assert_eq!(worker.write_ops, 1);
        assert_eq!(worker.completed_ops, 1);
    }

    #[test]
    fn fua_refusal_never_reissues_the_stage_or_the_barrier() {
        for (admitted, errno) in [(false, libc::EAGAIN), (true, libc::EAGAIN), (true, libc::EIO)] {
            let mut worker = DataQueueWorker::new(0, test_geometry());
            let mut backend = RawErrBackend::new(errno);
            backend.permit_write = admitted;
            let result = worker.process_one_with_buffers(
                &mut backend, 4, &io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 8, DEMO_BUFFER_ADDR), None, Some(&[0x4d; 4096]),
            );
            assert!(matches!(result, Err(DataQueueWorkerError::BackingStoreError(code)) if code == -errno));
            assert_eq!((backend.writes, backend.barriers), (1, usize::from(admitted)));
            assert_eq!(worker.completed_ops, 0);
        }
    }

    #[test]
    fn worker_write_with_fua_succeeds() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let fua_write_payload = vec![0xEF; 4096];
        let result = worker
            .process_one_with_buffers(
                &mut image,
                4,
                &io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 8, DEMO_BUFFER_ADDR),
                None,
                Some(&fua_write_payload),
            )
            .expect("FUA write should succeed");
        assert_eq!(result.request_class, BlockVolumeRequestClass::Write);
        assert_eq!(
            result.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(result.io_cmd.result, 4096);
        assert_eq!(worker.bytes_written, 4096);
    }

    #[test]
    fn worker_flush_succeeds() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let desc = io_desc(UBLK_IO_OP_FLUSH, 0, 0, 0, 0);
        let result = worker
            .process_one(&mut image, 5, &desc)
            .expect("flush should succeed");
        assert_eq!(desc.start_sector, 0);
        assert_eq!(desc.count_or_zones, 0);
        assert_eq!(desc.addr, 0);
        assert_eq!(result.request_class, BlockVolumeRequestClass::Flush);
        assert_eq!(
            result.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(result.io_cmd.result, UBLK_IO_RES_OK);
        assert_eq!(result.byte_count, 0);
        assert_eq!(worker.flush_ops, 1);
        assert_eq!(worker.completed_ops, 1);
    }

    #[test]
    fn worker_flush_accepts_linux_synthetic_sector_sentinel() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);

        let result = worker
            .process_one(&mut image, 6, &io_desc(UBLK_IO_OP_FLUSH, 0, u64::MAX, 0, 0))
            .expect("Linux synthetic FLUSH sector sentinel should succeed");

        assert_eq!(result.request_class, BlockVolumeRequestClass::Flush);
        assert_eq!(
            result.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(result.io_cmd.result, UBLK_IO_RES_OK);
        assert_eq!(result.byte_count, 0);
        assert_eq!(worker.flush_ops, 1);
        assert_eq!(worker.completed_ops, 1);
        assert_eq!(worker.error_ops, 0);
        assert_eq!(worker.barrier_audit.flush_count, 1);
    }

    #[test]
    fn worker_io_uring_flush_accepts_linux_synthetic_sector_sentinel() {
        let geometry = test_geometry();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("io-uring-flush.img");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(path)
            .expect("open io_uring image");
        file.set_len(4096).expect("size io_uring image");
        let mut dispatcher =
            UblkIoUringDispatcher::new(file.as_fd()).expect("create io_uring dispatcher");
        let mut worker = DataQueueWorker::new(0, geometry);

        let result = worker
            .process_one_io_uring(
                &mut dispatcher,
                7,
                &io_desc(UBLK_IO_OP_FLUSH, 0, u64::MAX, 0, 0),
                None,
                None,
            )
            .expect("Linux synthetic FLUSH sector sentinel should reach io_uring fsync");

        assert_eq!(result.request_class, BlockVolumeRequestClass::Flush);
        assert_eq!(result.io_cmd.result, UBLK_IO_RES_OK);
        assert_eq!(worker.flush_ops, 1);
        assert_eq!(worker.completed_ops, 1);
        assert_eq!(worker.error_ops, 0);
        assert_eq!(dispatcher.flush_ops, 1);
    }

    #[test]
    fn worker_flush_rejects_range_and_buffer_shape() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);

        let start_sector =
            worker.process_one(&mut image, 5, &io_desc(UBLK_IO_OP_FLUSH, 0, 8, 0, 0));
        assert_eq!(
            start_sector.unwrap_err(),
            DataQueueWorkerError::RangeOnFlush
        );

        let count = worker.process_one(&mut image, 6, &io_desc(UBLK_IO_OP_FLUSH, 0, 0, 8, 0));
        assert_eq!(count.unwrap_err(), DataQueueWorkerError::RangeOnFlush);

        assert_eq!(
            worker
                .process_one(
                    &mut image,
                    7,
                    &io_desc(UBLK_IO_OP_FLUSH, 0, 0, 0, DEMO_BUFFER_ADDR),
                )
                .unwrap_err(),
            DataQueueWorkerError::UnexpectedBufferAddress
        );

        assert_eq!(worker.flush_ops, 0);
        assert_eq!(worker.completed_ops, 0);
        assert_eq!(worker.error_ops, 3);
    }

    #[test]
    fn worker_discard_succeeds() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker
            .process_one(&mut image, 6, &io_desc(UBLK_IO_OP_DISCARD, 0, 0, 8, 0))
            .expect("discard should succeed");
        assert_eq!(result.request_class, BlockVolumeRequestClass::Discard);
        assert_eq!(result.io_cmd.result, UBLK_IO_RES_OK);
        assert_eq!(worker.discard_ops, 1);
        assert_eq!(worker.completed_ops, 1);
    }

    #[test]
    fn worker_write_zeroes_succeeds() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        for flags in [0, UBLK_IO_F_FUA] {
            let result = worker
                .process_one(&mut image, 7, &io_desc(UBLK_IO_OP_WRITE_ZEROES, flags, 0, 8, 0))
                .expect("write_zeroes should succeed");
            assert_eq!(result.request_class, BlockVolumeRequestClass::WriteZeroes);
            assert_eq!(result.io_cmd.result, UBLK_IO_RES_OK);
            assert_eq!(worker.barrier_audit.total_entries(), u64::from(flags != 0));
        }
        assert_eq!(worker.write_zeroes_ops, 2);
        assert_eq!(worker.completed_ops, 2);
    }

    #[test]
    fn worker_run_bounded_processes_multiple_descriptors_in_order() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(1, geometry);

        let descriptors: Vec<(u16, UblkSrvIoDesc)> = vec![
            (10, io_desc(UBLK_IO_OP_WRITE, 0, 0, 8, DEMO_BUFFER_ADDR)),
            (
                11,
                io_desc(UBLK_IO_OP_READ, 0, 0, 8, DEMO_BUFFER_ADDR + 4096),
            ),
            (12, io_desc(UBLK_IO_OP_FLUSH, 0, 0, 0, 0)),
        ];

        let report = worker.run_bounded(&mut image, &descriptors);
        assert_eq!(report.queue_id, 1);
        assert_eq!(report.results.len(), 3);
        assert_eq!(report.write_ops, 0);
        assert_eq!(report.read_ops, 1);
        assert_eq!(report.flush_ops, 1);
        assert_eq!(report.completed_ops, 2);
        assert_eq!(report.error_ops, 1);
        assert_eq!(report.bytes_written, 0);
        assert_eq!(report.bytes_read, 4096);

        // Write without buffer now correctly errors
        assert_eq!(report.results[0].tag, 10);
        assert_eq!(
            report.results[0].request_class,
            BlockVolumeRequestClass::Write
        );
        assert!(
            report.results[0].io_cmd.result < 0,
            "write without buffer must error"
        );
        assert_eq!(report.results[1].tag, 11);
        assert_eq!(
            report.results[1].request_class,
            BlockVolumeRequestClass::Read
        );
        assert_eq!(
            report.results[1].completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(report.results[1].io_cmd.result, 4096);
        assert_eq!(report.results[2].tag, 12);
        assert_eq!(
            report.results[2].request_class,
            BlockVolumeRequestClass::Flush
        );
        assert_eq!(
            report.results[2].completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(report.results[2].io_cmd.result, UBLK_IO_RES_OK);
    }

    #[test]
    fn worker_run_bounded_handles_errors_without_stopping() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(2, geometry);

        let descriptors: Vec<(u16, UblkSrvIoDesc)> = vec![
            (20, io_desc(UBLK_IO_OP_READ, 0, 0, 8, DEMO_BUFFER_ADDR)),
            (21, io_desc(0xff, 0, 0, 0, 0)),
            (
                22,
                io_desc(UBLK_IO_OP_WRITE, 0, 0, 8, DEMO_BUFFER_ADDR + 4096),
            ),
            (23, io_desc(UBLK_IO_OP_FLUSH, 0, 0, 0, 0)),
        ];

        let report = worker.run_bounded(&mut image, &descriptors);
        assert_eq!(report.results.len(), 4);
        assert_eq!(report.completed_ops, 2);
        assert_eq!(report.error_ops, 2);
        assert_eq!(report.unsupported_ops, 1);

        assert_eq!(
            report.results[0].completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(report.results[1].io_cmd.result, -95);
        // Write without buffer now correctly errors
        assert!(
            report.results[2].io_cmd.result < 0,
            "write without buffer must error, got {}",
            report.results[2].io_cmd.result
        );
        assert_eq!(
            report.results[3].completion_class,
            BlockVolumeCompletionClass::Completed
        );
    }

    #[test]
    fn worker_run_bounded_empty_descriptors_is_noop() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(3, geometry);
        let report = worker.run_bounded(&mut image, &[]);
        assert_eq!(report.results.len(), 0);
        assert_eq!(report.completed_ops, 0);
        assert_eq!(report.error_ops, 0);
    }

    #[test]
    fn worker_write_then_read_round_trip_through_worker() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(4, geometry);
        let write_payload = vec![0xA5; 4096];

        let write_result = worker
            .process_one_with_buffers(
                &mut image,
                30,
                &io_desc(UBLK_IO_OP_WRITE, 0, 0, 8, DEMO_BUFFER_ADDR),
                None,
                Some(&write_payload),
            )
            .expect("write");
        assert_eq!(
            write_result.completion_class,
            BlockVolumeCompletionClass::Completed
        );

        let flush_result = worker
            .process_one(&mut image, 31, &io_desc(UBLK_IO_OP_FLUSH, 0, 0, 0, 0))
            .expect("flush");
        assert_eq!(
            flush_result.completion_class,
            BlockVolumeCompletionClass::Completed
        );

        let mut read_buffer = vec![0; 4096];
        let read_result = worker
            .process_one_with_buffers(
                &mut image,
                32,
                &io_desc(UBLK_IO_OP_READ, 0, 0, 8, DEMO_BUFFER_ADDR + 8192),
                Some(&mut read_buffer),
                None,
            )
            .expect("read");
        assert_eq!(
            read_result.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(read_result.byte_count, 4096);
        assert_eq!(read_buffer, write_payload);

        assert_eq!(worker.write_ops, 1);
        assert_eq!(worker.flush_ops, 1);
        assert_eq!(worker.read_ops, 1);
        assert_eq!(worker.completed_ops, 3);
    }

    #[test]
    fn worker_write_rejects_zero_length() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker.process_one(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_WRITE, 0, 0, 0, DEMO_BUFFER_ADDR),
        );
        assert_eq!(
            result.unwrap_err(),
            DataQueueWorkerError::ZeroLengthDataOperation
        );
    }

    #[test]
    fn worker_zero_length_fua_write_completes_as_barrier() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let result = worker
            .process_one(
                &mut image,
                0,
                &io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 0, DEMO_BUFFER_ADDR),
            )
            .expect("zero-length FUA write should complete as a barrier");

        assert_eq!(result.request_class, BlockVolumeRequestClass::Write);
        assert_eq!(
            result.completion_class,
            BlockVolumeCompletionClass::Completed
        );
        assert_eq!(result.io_cmd.result, UBLK_IO_RES_OK);
        assert_eq!(result.byte_count, 0);
        assert_eq!(worker.write_ops, 1);
        assert_eq!(worker.completed_ops, 1);
        assert_eq!(worker.error_ops, 0);
    }

    #[test]
    fn worker_write_rejects_unsupported_raw_flags() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);

        // UBLK_IO_F_NEED_REG_BUF (1 << 17) is now accepted; write proceeds.
        let result = worker.process_one(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_WRITE, 1 << 17, 0, 8, DEMO_BUFFER_ADDR),
        );
        assert_eq!(
            result.unwrap_err(),
            DataQueueWorkerError::MissingBufferAddress
        );
    }

    #[test]
    fn worker_rejects_short_data_buffers() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker = DataQueueWorker::new(0, geometry);
        let short_write = vec![0xA5; 2048];
        let write = worker.process_one_with_buffers(
            &mut image,
            0,
            &io_desc(UBLK_IO_OP_WRITE, 0, 0, 8, DEMO_BUFFER_ADDR),
            None,
            Some(&short_write),
        );
        assert_eq!(
            write.unwrap_err(),
            DataQueueWorkerError::PayloadBufferTooShort
        );

        let mut short_read = vec![0; 2048];
        let read = worker.process_one_with_buffers(
            &mut image,
            1,
            &io_desc(UBLK_IO_OP_READ, 0, 0, 8, DEMO_BUFFER_ADDR),
            Some(&mut short_read),
            None,
        );
        assert_eq!(
            read.unwrap_err(),
            DataQueueWorkerError::PayloadBufferTooShort
        );
    }

    #[test]
    fn worker_error_linux_errno_mapping() {
        assert_eq!(
            DataQueueWorkerError::UnsupportedOperation.linux_errno(),
            -95
        );
        assert_eq!(
            DataQueueWorkerError::UnsupportedWriteSame.linux_errno(),
            -95
        );
        assert_eq!(
            DataQueueWorkerError::UnsupportedZonedOperation.linux_errno(),
            -95
        );
        assert_eq!(DataQueueWorkerError::UnsupportedFlags.linux_errno(), -22);
        assert_eq!(DataQueueWorkerError::OutOfRange.linux_errno(), -22);
        assert_eq!(
            DataQueueWorkerError::ZeroLengthDataOperation.linux_errno(),
            -22
        );
        assert_eq!(
            DataQueueWorkerError::MissingBufferAddress.linux_errno(),
            -22
        );
        assert_eq!(DataQueueWorkerError::RangeOnFlush.linux_errno(), -22);
        assert_eq!(
            DataQueueWorkerError::UnexpectedBufferAddress.linux_errno(),
            -22
        );
        assert_eq!(
            DataQueueWorkerError::PayloadBufferTooShort.linux_errno(),
            -22
        );
        assert_eq!(
            DataQueueWorkerError::BackingStoreError(-5).linux_errno(),
            -5
        );
    }

    #[test]
    fn failed_barriers_never_complete_with_a_byte_count_or_a_stale_root() {
        let payload = [0x56; 4096];
        for (raw, expected) in [
            (libc::ENOSPC, -libc::ENOSPC),
            (0, -libc::EIO),
            (i32::MIN, -libc::EIO),
        ] {
            let mut backend = RawErrBackend::new(raw);
            backend.permit_write = true; // Exercise the post-write FUA flush, not a rejected write.
            let mut worker = DataQueueWorker::new(0, test_geometry());
            for desc in [
                io_desc(UBLK_IO_OP_FLUSH, 0, 0, 0, 0),
                io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 0, 0),
                io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 8, DEMO_BUFFER_ADDR),
                io_desc(UBLK_IO_OP_WRITE_ZEROES, UBLK_IO_F_FUA, 0, 8, 0),
            ] {
                let error = worker
                    .process_one_with_buffers(&mut backend, 0, &desc, None, Some(&payload))
                    .unwrap_err();
                assert_eq!(
                    error.linux_errno(),
                    expected,
                    "op_flags={} raw={raw}",
                    desc.op_flags
                );
            }
            assert_eq!(worker.completed_ops, 0);
            assert_eq!(worker.barrier_audit.failed_count, 4);
        }
    }

    #[test]
    fn worker_propagates_raw_enospc_from_backend_io_error() {
        let geometry = test_geometry();
        let mut backend = RawErrBackend::new(libc::ENOSPC);
        let mut worker = DataQueueWorker::new(0, geometry);
        let payload = vec![0x5a; 4096];

        let err = worker
            .process_one_with_buffers(
                &mut backend,
                7,
                &io_desc(UBLK_IO_OP_WRITE, 0, 0, 8, DEMO_BUFFER_ADDR),
                None,
                Some(&payload),
            )
            .unwrap_err();

        assert_eq!(err, DataQueueWorkerError::BackingStoreError(-libc::ENOSPC));
        assert_eq!(err.linux_errno(), -libc::ENOSPC);
    }

    #[test]
    fn worker_multiple_queue_ids_are_independent() {
        let geometry = test_geometry();
        let (_dir, mut image) = test_image();
        let mut worker_q0 = DataQueueWorker::new(0, geometry);
        let mut worker_q1 = DataQueueWorker::new(1, geometry);

        let r0 = worker_q0
            .process_one(
                &mut image,
                0,
                &io_desc(UBLK_IO_OP_READ, 0, 0, 8, DEMO_BUFFER_ADDR),
            )
            .expect("q0 read");
        let q1_write_payload = vec![0x33; 4096];
        let r1 = worker_q1
            .process_one_with_buffers(
                &mut image,
                0,
                &io_desc(UBLK_IO_OP_WRITE, 0, 0, 8, DEMO_BUFFER_ADDR + 4096),
                None,
                Some(&q1_write_payload),
            )
            .expect("q1 write");

        assert_eq!(r0.io_cmd.q_id, 0);
        assert_eq!(r1.io_cmd.q_id, 1);
        assert_eq!(worker_q0.read_ops, 1);
        assert_eq!(worker_q0.write_ops, 0);
        assert_eq!(worker_q1.read_ops, 0);
        assert_eq!(worker_q1.write_ops, 1);
    }

    #[test]
    fn worker_smoke_payload_is_deterministic_and_non_zero() {
        let payload = data_queue_worker_smoke_payload(4096);
        assert_eq!(payload, data_queue_worker_smoke_payload(4096));
        assert_eq!(payload.len(), 4096);
        assert!(payload.iter().any(|byte| *byte != 0));
        assert!(payload.windows(2).any(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn image_write_wrong_unit_cannot_mutate_another_offset_or_flush() {
        let (dir, mut image) = test_image();
        let mut geometry = test_geometry();
        geometry.block_size_bytes = 8192;
        geometry.block_count /= 2;
        let mut worker = DataQueueWorker::new(0, geometry);
        let mut bytes = vec![0; 4 * 4096];
        for (n, b) in bytes.chunks_mut(4096).enumerate() {
            b.fill(0x31 + n as u8);
        }
        image.write_blocks(0, &bytes).unwrap();
        let dirty = image.dirty_epochs.len();
        let desc = io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 16, 16, DEMO_BUFFER_ADDR);
        let reply = worker
            .process_one_with_buffers(&mut image, 0, &desc, None, Some(&[0x76; 8192]))
            .map(|r| r.io_cmd.result)
            .unwrap_or_else(|e| e.linux_errno());
        let actual = image
            .read_blocks(tidefs_block_volume_adapter_core::BlockRangeRecord::new(
                0, 4,
            ))
            .unwrap()
            .1
            .unwrap();
        assert_eq!(
            (
                reply,
                actual == bytes,
                image.dirty_epochs.len() - dirty,
                image.flush_barriers.len()
            ),
            (-libc::EINVAL, true, 0, 0)
        );
        // Reattach with matching block units. This time the two written blocks
        // must be the ones named by the sector descriptor, including after reopen.
        let geometry = image.geometry;
        let mut worker = DataQueueWorker::new(0, geometry);
        assert_eq!(
            worker
                .process_one_with_buffers(&mut image, 0, &desc, None, Some(&[0x76; 8192]))
                .unwrap()
                .io_cmd
                .result,
            8192
        );
        let fresh = &image.dirty_epochs[dirty..];
        assert_eq!(fresh.len(), 1);
        assert_eq!(
            fresh[0].range,
            tidefs_block_volume_adapter_core::BlockRangeRecord::new(2, 2)
        );
        assert!(fresh[0].sealed_for_flush);
        assert_eq!(image.flush_barriers.len(), 1);
        assert!(image.flush_barriers[0]
            .covered_epoch_ids
            .contains(&fresh[0].epoch_id));
        drop(image);
        let image =
            BlockVolumeFileImage::reopen_existing(dir.path().join("test.img"), geometry).unwrap();
        bytes[8192..].fill(0x76);
        assert_eq!(
            image
                .read_blocks(tidefs_block_volume_adapter_core::BlockRangeRecord::new(
                    0, 4
                ))
                .unwrap()
                .1
                .unwrap(),
            bytes
        );
    }

    #[test]
    fn image_read_worker_preserves_refusal_and_allows_next_read() {
        let (_dir, mut image) = test_image();
        let end = image.geometry.block_count;
        let mut advertised = image.geometry;
        advertised.block_count += 1;
        let mut worker = DataQueueWorker::new(0, advertised);
        image.write_blocks(end - 1, &[0x59; 4096]).unwrap();
        let mut buf = [0xa6; 4096];
        let sector = (end as u64) * 8;
        let run = |worker: &mut DataQueueWorker,
                   image: &mut BlockVolumeFileImage,
                   start,
                   buf: &mut [u8]| {
            worker.process_one_with_buffers(
                image,
                0,
                &io_desc(UBLK_IO_OP_READ, 0, start, 8, 0x1000),
                Some(buf),
                None,
            )
        };
        // The worker admits the range; the backing image itself refuses it.
        let refusal = run(&mut worker, &mut image, sector, &mut buf).unwrap();
        assert_eq!(
            refusal.completion_class,
            BlockVolumeCompletionClass::RefusedOutOfBounds
        );
        assert_eq!(
            (
                refusal.io_cmd.result,
                worker.completed_ops,
                worker.bytes_read
            ),
            (-libc::EINVAL, 0, 0)
        );
        assert_eq!(buf, [0xa6; 4096]);
        assert_eq!(
            run(&mut worker, &mut image, sector - 8, &mut buf)
                .unwrap()
                .io_cmd
                .result,
            4096
        );
        assert_eq!(buf, [0x59; 4096]);
        assert_eq!((worker.completed_ops, worker.bytes_read), (1, 4096));
    }

    #[test]
    fn image_range_refused_discard_does_not_complete_or_change_bytes() {
        let (dir, mut image) = test_image();
        image.geometry.discard_granularity_blocks = 2;
        let mut expected = vec![0x5c; 4 * 4096];
        image.write_blocks(0, &expected).unwrap();
        let mut worker = DataQueueWorker::new(0, image.geometry);
        let desc = io_desc(UBLK_IO_OP_DISCARD, 0, 8, 8, 0);
        let result = worker
            .process_one(&mut image, 0, &desc)
            .map(|r| r.io_cmd.result)
            .unwrap_or_else(|e| e.linux_errno());
        let bytes = image
            .read_blocks(tidefs_block_volume_adapter_core::BlockRangeRecord::new(
                1, 1,
            ))
            .unwrap()
            .1
            .unwrap();
        assert_eq!(bytes, vec![0x5c; 4096]);
        assert_eq!(
            (
                result,
                worker.completed_ops,
                image.flush_barriers.len(),
                image.discard_intents.len()
            ),
            (-libc::EINVAL, 0, 0, 0)
        );
        // Retry on the same queue with one aligned discard unit. After close,
        // the following blocks must retain the bytes written before the refusal.
        let retry = io_desc(UBLK_IO_OP_DISCARD, 0, 0, 16, 0);
        assert_eq!(
            worker
                .process_one(&mut image, 0, &retry)
                .unwrap()
                .io_cmd
                .result,
            0
        );
        assert_eq!(worker.completed_ops, 1);
        assert_eq!(image.discard_intents.len(), 1);
        assert_eq!(
            image.discard_intents[0].range,
            tidefs_block_volume_adapter_core::BlockRangeRecord::new(0, 2)
        );
        image.flush().unwrap();
        let geometry = image.geometry;
        drop(image);
        let reopened =
            BlockVolumeFileImage::reopen_existing(dir.path().join("test.img"), geometry).unwrap();
        expected[..2 * 4096].fill(0);
        assert_eq!(
            reopened
                .read_blocks(tidefs_block_volume_adapter_core::BlockRangeRecord::new(
                    0, 4
                ))
                .unwrap()
                .1
                .unwrap(),
            expected
        );
    }

    #[test]
    fn raw_backend_errors_never_complete_data_or_ranges_as_success() {
        let payload = [0x56; 4096];
        for (raw, expected) in [
            (-7, -libc::EIO),
            (0, -libc::EIO),
            (i32::MIN, -libc::EIO),
            (4096, -libc::EIO),
            (4095, -4095),
            (libc::ENOSPC, -libc::ENOSPC),
        ] {
            let mut backend = RawErrBackend::new(raw);
            let mut worker = DataQueueWorker::new(0, test_geometry());
            for (op, addr) in [
                (UBLK_IO_OP_READ, DEMO_BUFFER_ADDR),
                (UBLK_IO_OP_WRITE, DEMO_BUFFER_ADDR),
                (UBLK_IO_OP_DISCARD, 0),
                (UBLK_IO_OP_WRITE_ZEROES, 0),
            ] {
                let mut dst = [0xa7; 4096];
                let err = worker
                    .process_one_with_buffers(
                        &mut backend,
                        0,
                        &io_desc(op, 0, 0, 8, addr),
                        Some(&mut dst),
                        Some(&payload),
                    )
                    .unwrap_err();
                assert_eq!(err.linux_errno(), expected, "op={op} raw={raw}");
                assert_eq!(dst, [0xa7; 4096]);
            }
            assert_eq!(worker.completed_ops, 0);
        }
    }
}
