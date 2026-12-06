// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// io_uring-based block I/O dispatch for ublk data-plane operations.
//
// When the --io-uring flag is set, this module provides an alternative
// I/O path that submits read/write/flush SQEs through an io_uring ring
// targeting the backing file descriptor, bypassing the synchronous
// pread/pwrite calls in BlockVolumeFileImage.
#![allow(unsafe_code)]

mod batch;
mod blocking;
mod keep_size;
mod positional_data;
mod result;
mod retirement;
use tidefs_block_volume_adapter_ublk_control_runtime::completion_errno;
mod write_mode;

use batch::Batch;
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::{FileExt, FileTypeExt};

use io_uring::{cqueue, opcode, squeue, types, IoUring};

/// Minimum ring entries for the io_uring block I/O dispatch ring.
const UBLK_IO_URING_DISPATCH_RING_ENTRIES: u32 = 256;

/// Result of a single reaped io_uring completion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UblkIoCompletionResult {
    Read { tag: u64, bytes: usize },
    Write { tag: u64, bytes: usize },
    Flush { tag: u64 },
    Discard { tag: u64 },
    WriteZeroes { tag: u64 },
    Error { tag: u64, errno: i32 },
}

impl UblkIoCompletionResult {
    #[must_use]
    pub fn tag(self) -> u64 {
        match self {
            Self::Read { tag, .. }
            | Self::Write { tag, .. }
            | Self::Flush { tag }
            | Self::Discard { tag }
            | Self::WriteZeroes { tag }
            | Self::Error { tag, .. } => tag,
        }
    }

    #[must_use]
    pub fn is_ok(self) -> bool {
        !matches!(self, Self::Error { .. })
    }

    fn into_bytes(self) -> Result<usize, UblkIoUringDispatcherError> {
        match self {
            Self::Read { bytes, .. } | Self::Write { bytes, .. } => Ok(bytes),
            Self::Flush { .. } | Self::Discard { .. } | Self::WriteZeroes { .. } => Ok(0),
            Self::Error { errno, .. } => Err(UblkIoUringDispatcherError::BackingStoreError(
                completion_errno::raw(Some(errno)),
            )),
        }
    }
}

/// io_uring-based block I/O dispatcher for the backing file.
///
/// Owns a dedicated [`IoUring`] instance configured for the backing
/// file fd and submits read/write/flush operations through standard
/// io_uring SQEs (`IORING_OP_READ`, `IORING_OP_WRITE`, `IORING_OP_FSYNC`).
///
/// Deferred submissions can flush, discard, or zero a range, but cannot borrow a data buffer.
/// Use `read_at` and `write_at` for data transfers.
///
/// ```compile_fail,E0599
/// use tidefs_block_volume_adapter_daemon::ublk_io_uring::UblkIoUringDispatcher;
/// let _ = UblkIoUringDispatcher::submit_read;
/// ```
/// ```compile_fail,E0599
/// use tidefs_block_volume_adapter_daemon::ublk_io_uring::UblkIoUringDispatcher;
/// let _ = UblkIoUringDispatcher::submit_write;
/// ```
pub struct UblkIoUringDispatcher {
    ring: Option<IoUring<squeue::Entry, cqueue::Entry>>,
    backing_fd: File,
    next_tag: u64,
    inflight: HashMap<u64, InflightOp>,
    /// Accumulated bytes read since construction.
    pub bytes_read: u64,
    /// Accumulated bytes written since construction.
    pub bytes_written: u64,
    /// Number of read operations completed.
    pub read_ops: u64,
    /// Number of write operations completed.
    pub write_ops: u64,
    /// Number of flush operations completed.
    pub flush_ops: u64,
    /// Number of discard operations completed.
    pub discard_ops: u64,
    /// Number of write_zeroes operations completed.
    pub write_zeroes_ops: u64,
    /// Number of operations completed successfully.
    pub completed_ops: u64,
    /// Number of operations that returned an error.
    pub error_ops: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InflightOp {
    Read(u32),
    Write(u32),
    Fsync,
    Discard,
    WriteZeroes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UblkIoUringDispatcherError {
    IoUringSetupErrno(i32),
    IoUringSetupMissingErrno,
    IoUringSubmitErrno(i32),
    IoUringSubmitMissingErrno,
    SubmissionQueueFull,
    OutstandingRequests,
    RingClosed,
    UnsupportedOperation,
    InvalidDescriptor,
    BackingStoreError(i32),
}

impl UblkIoUringDispatcherError {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IoUringSetupErrno(_) => "io_uring_setup_errno",
            Self::IoUringSetupMissingErrno => "io_uring_setup_missing_errno",
            Self::IoUringSubmitErrno(_) => "io_uring_submit_errno",
            Self::IoUringSubmitMissingErrno => "io_uring_submit_missing_errno",
            Self::SubmissionQueueFull => "submission_queue_full",
            Self::OutstandingRequests => "outstanding_requests",
            Self::RingClosed => "ring_closed",
            Self::UnsupportedOperation => "unsupported_operation",
            Self::InvalidDescriptor => "invalid_descriptor",
            Self::BackingStoreError(_) => "backing_store_error",
        }
    }

    #[must_use]
    pub const fn linux_errno(self) -> i32 {
        match self {
            Self::BackingStoreError(errno) => completion_errno::signed(errno),
            Self::IoUringSetupErrno(errno) | Self::IoUringSubmitErrno(errno) => {
                completion_errno::raw(Some(errno))
            }
            Self::IoUringSetupMissingErrno | Self::IoUringSubmitMissingErrno => -libc::EIO,
            Self::SubmissionQueueFull | Self::OutstandingRequests => -libc::EBUSY,
            Self::RingClosed => -libc::EIO,
            Self::UnsupportedOperation => -libc::EOPNOTSUPP,
            Self::InvalidDescriptor => -libc::EINVAL,
        }
    }
}

impl UblkIoUringDispatcher {
    /// Retain the same open file description even after the caller drops its handle.
    pub fn new(backing: BorrowedFd<'_>) -> Result<Self, UblkIoUringDispatcherError> {
        let backing_fd = backing.try_clone_to_owned().map_err(|error| {
            UblkIoUringDispatcherError::BackingStoreError(completion_errno::raw(
                error.raw_os_error(),
            ))
        })?;
        let ring = IoUring::<squeue::Entry, cqueue::Entry>::builder()
            .build(UBLK_IO_URING_DISPATCH_RING_ENTRIES)
            .map_err(|err| {
                UblkIoUringDispatcherError::IoUringSetupErrno(err.raw_os_error().unwrap_or(0))
            })?;
        Ok(Self {
            ring: Some(ring),
            backing_fd: File::from(backing_fd),
            next_tag: 0,
            inflight: HashMap::with_capacity(UBLK_IO_URING_DISPATCH_RING_ENTRIES as usize),
            bytes_read: 0,
            bytes_written: 0,
            read_ops: 0,
            write_ops: 0,
            flush_ops: 0,
            discard_ops: 0,
            write_zeroes_ops: 0,
            completed_ops: 0,
            error_ops: 0,
        })
    }

    #[must_use]
    pub fn queue_processed(&self) -> bool {
        self.completed_ops > 0 || self.error_ops > 0
    }

    #[must_use]
    pub fn inflight_count(&self) -> usize {
        self.inflight.len()
    }

    // ── Blocking single-operation methods ────────────────────────────

    pub fn read_at(
        &mut self,
        offset: u64,
        dst: &mut [u8],
    ) -> Result<usize, UblkIoUringDispatcherError> {
        let len = positional_data::length(offset, dst.len())?;
        let entry = opcode::Read::new(
            types::Fd(self.backing_fd.as_raw_fd()),
            dst.as_mut_ptr(),
            len,
        )
        .offset(offset)
        .build();
        // SAFETY: dst is exclusively borrowed for the entire blocking call.
        unsafe { self.run_blocking(InflightOp::Read(len), entry) }
    }

    /// Keep the shared file status flags stable until the write completes.
    pub fn write_at(
        &mut self,
        offset: u64,
        src: &[u8],
    ) -> Result<usize, UblkIoUringDispatcherError> {
        self.check_write_mode(true)?;
        let len = positional_data::length(offset, src.len())?;
        let entry = opcode::Write::new(types::Fd(self.backing_fd.as_raw_fd()), src.as_ptr(), len)
            .offset(offset)
            .build();
        // SAFETY: src stays readable and immutably borrowed until retirement.
        unsafe { self.run_blocking(InflightOp::Write(len), entry) }
    }

    /// A data-free FUA write still requires write access. Append mode is fine:
    /// the fsync does not issue a positioned write or change the file length.
    pub(crate) fn flush_write_barrier(&mut self) -> Result<(), UblkIoUringDispatcherError> {
        self.check_write_mode(false)?;
        self.flush()
    }

    fn check_write_mode(&self, positioned: bool) -> Result<(), UblkIoUringDispatcherError> {
        // SAFETY: F_GETFL takes only the backing fd and returns its current flags.
        let flags = unsafe { libc::fcntl(self.backing_fd.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(UblkIoUringDispatcherError::BackingStoreError(
                completion_errno::raw(std::io::Error::last_os_error().raw_os_error()),
            ));
        }
        write_mode::check(
            matches!(flags & libc::O_ACCMODE, libc::O_WRONLY | libc::O_RDWR),
            flags & libc::O_APPEND != 0,
            positioned,
        )
    }

    pub fn flush(&mut self) -> Result<(), UblkIoUringDispatcherError> {
        let entry = opcode::Fsync::new(types::Fd(self.backing_fd.as_raw_fd())).build();
        // SAFETY: fsync carries no borrowed memory.
        unsafe { self.run_blocking(InflightOp::Fsync, entry) }.map(|_| ())
    }

    pub fn discard_at(&mut self, offset: u64, len: u64) -> Result<(), UblkIoUringDispatcherError> {
        self.fallocate_or_zero_fill(
            InflightOp::Discard,
            offset,
            len,
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
        )
    }

    pub fn write_zeroes_at(
        &mut self,
        offset: u64,
        len: u64,
    ) -> Result<(), UblkIoUringDispatcherError> {
        self.fallocate_or_zero_fill(
            InflightOp::WriteZeroes,
            offset,
            len,
            libc::FALLOC_FL_ZERO_RANGE | libc::FALLOC_FL_KEEP_SIZE,
        )
    }

    // ── Batch submission methods ─────────────────────────────────────

    pub fn submit_flush(&mut self) -> Result<u64, UblkIoUringDispatcherError> {
        self.enqueue(Batch::Flush)
    }

    pub fn submit_discard(
        &mut self,
        offset: u64,
        len: u64,
    ) -> Result<u64, UblkIoUringDispatcherError> {
        positional_data::mutation(offset, len)?;
        self.enqueue(Batch::Discard(offset, len))
    }

    pub fn submit_write_zeroes(
        &mut self,
        offset: u64,
        len: u64,
    ) -> Result<u64, UblkIoUringDispatcherError> {
        positional_data::mutation(offset, len)?;
        self.enqueue(Batch::WriteZeroes(offset, len))
    }

    /// Submit all pending SQEs. Returns the number submitted.
    pub fn submit_all(&mut self) -> Result<usize, UblkIoUringDispatcherError> {
        self.ring
            .as_ref()
            .ok_or(UblkIoUringDispatcherError::RingClosed)?
            .submit()
            .map_err(|err| {
                UblkIoUringDispatcherError::IoUringSubmitErrno(err.raw_os_error().unwrap_or(0))
            })
    }

    /// Submit pending SQEs and wait for at least `want` completions.
    pub fn submit_and_wait(&mut self, want: usize) -> Result<usize, UblkIoUringDispatcherError> {
        self.ring
            .as_ref()
            .ok_or(UblkIoUringDispatcherError::RingClosed)?
            .submit_and_wait(want)
            .map_err(|err| {
                UblkIoUringDispatcherError::IoUringSubmitErrno(err.raw_os_error().unwrap_or(0))
            })
    }

    /// Poll the CQ and reap all available completions. Non-blocking.
    pub fn reap_completions(&mut self) -> Vec<UblkIoCompletionResult> {
        let mut results = Vec::new();
        // Drain available CQEs in a loop (no borrow conflict since we
        // drop the CompletionQueue after each iteration).
        loop {
            let cqe = self.ring.as_mut().and_then(|r| r.completion().next());
            let Some(cqe) = cqe else {
                break;
            };
            if let Some(done) = self.record_cqe(cqe.user_data(), cqe.result()) {
                results.push(done);
            }
        }
        results
    }

    // ── Private helpers ──────────────────────────────────────────────

    fn record_cqe(&mut self, tag: u64, result: i32) -> Option<UblkIoCompletionResult> {
        let op = self.inflight.remove(&tag)?;
        let bytes = match result::decode(op, result) {
            Ok(n) => n,
            Err(signed) => {
                self.error_ops += 1;
                return Some(UblkIoCompletionResult::Error {
                    tag,
                    errno: -signed,
                });
            }
        };
        self.completed_ops += 1;
        Some(match op {
            InflightOp::Read(_) => {
                self.read_ops += 1;
                self.bytes_read += bytes as u64;
                UblkIoCompletionResult::Read { tag, bytes }
            }
            InflightOp::Write(_) => {
                self.write_ops += 1;
                self.bytes_written += bytes as u64;
                UblkIoCompletionResult::Write { tag, bytes }
            }
            InflightOp::Fsync => {
                self.flush_ops += 1;
                UblkIoCompletionResult::Flush { tag }
            }
            InflightOp::Discard => {
                self.discard_ops += 1;
                UblkIoCompletionResult::Discard { tag }
            }
            InflightOp::WriteZeroes => {
                self.write_zeroes_ops += 1;
                UblkIoCompletionResult::WriteZeroes { tag }
            }
        })
    }

    fn alloc_tag(&mut self) -> u64 {
        let tag = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1);
        tag
    }

    fn fallocate_or_zero_fill(
        &mut self,
        op: InflightOp,
        offset: u64,
        len: u64,
        mode: i32,
    ) -> Result<(), UblkIoUringDispatcherError> {
        positional_data::mutation(offset, len)?;

        // SAFETY: fallocate is a C FFI call; backing_fd is a valid open fd;
        // offset and len are valid off_t values; mode is valid per the fallocate
        // mode flags.
        let rc = unsafe {
            libc::fallocate(
                self.backing_fd.as_raw_fd(),
                mode,
                offset as libc::off_t,
                len as libc::off_t,
            )
        };
        if rc == 0 {
            self.record_fallocate_completion(op);
            return Ok(());
        }

        let errno = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        if Self::can_zero_fill_after_fallocate_errno(errno) {
            self.zero_fill_at(offset, len)?;
            self.record_fallocate_completion(op);
            return Ok(());
        }

        self.error_ops += 1;
        Err(UblkIoUringDispatcherError::BackingStoreError(-errno))
    }

    const fn can_zero_fill_after_fallocate_errno(errno: i32) -> bool {
        matches!(errno, libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL)
    }

    fn zero_fill_at(&self, offset: u64, len: u64) -> Result<(), UblkIoUringDispatcherError> {
        self.check_write_mode(true)?;
        if offset > i64::MAX as u64 {
            return Err(UblkIoUringDispatcherError::InvalidDescriptor);
        }
        let backing_error = |err: std::io::Error| {
            UblkIoUringDispatcherError::BackingStoreError(completion_errno::raw(err.raw_os_error()))
        };
        let meta = self.backing_fd.metadata().map_err(backing_error)?;
        // KEEP_SIZE is relative to the held file, not its name. The owner must
        // exclude concurrent truncation until the last positioned write completes.
        let len = if meta.is_file() {
            keep_size::visible_bytes(meta.len(), offset, len)
        } else if meta.file_type().is_block_device() {
            len // Device capacity is not the inode's byte length.
        } else {
            return Err(UblkIoUringDispatcherError::UnsupportedOperation);
        };
        let zeroes = [0_u8; 64 * 1024];
        let mut written = 0_u64;
        while written < len {
            let chunk = (len - written).min(zeroes.len() as u64) as usize;
            let pos = offset
                .checked_add(written)
                .filter(|v| *v <= i64::MAX as u64)
                .ok_or(UblkIoUringDispatcherError::InvalidDescriptor)?;
            self.backing_fd
                .write_all_at(&zeroes[..chunk], pos)
                .map_err(backing_error)?;
            written += chunk as u64;
        }
        Ok(())
    }

    fn record_fallocate_completion(&mut self, op: InflightOp) {
        match op {
            InflightOp::Discard => self.discard_ops += 1,
            InflightOp::WriteZeroes => self.write_zeroes_ops += 1,
            InflightOp::Read(_) | InflightOp::Write(_) | InflightOp::Fsync => {}
        }
        self.completed_ops += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use tempfile::tempfile;

    fn create_tempfile_with_data(data: &[u8]) -> std::fs::File {
        let mut f = tempfile().expect("tempfile");
        f.write_all(data).expect("write data");
        f.flush().expect("flush");
        f
    }

    #[test]
    fn dispatcher_new_succeeds_with_valid_fd() {
        let file = create_tempfile_with_data(&[0u8; 4096]);
        let dispatcher = UblkIoUringDispatcher::new(file.as_fd());
        assert!(
            dispatcher.is_ok(),
            "dispatcher should be created with valid fd"
        );
        let d = dispatcher.unwrap();
        assert_eq!(d.completed_ops, 0);
        assert_eq!(d.error_ops, 0);
        assert_eq!(d.inflight_count(), 0);
    }

    #[test]
    fn dropping_the_dispatcher_does_not_close_the_callers_file() {
        use std::os::unix::fs::FileExt;
        let file = create_tempfile_with_data(b"kept");
        drop(UblkIoUringDispatcher::new(file.as_fd()).unwrap());
        let mut bytes = [0; 4];
        file.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes, b"kept");
    }

    #[test]
    fn backing_mode_checks_current_flags_on_blocking_writes() {
        use std::io::{Seek, SeekFrom};
        use std::os::unix::fs::FileExt;
        let mut file = create_tempfile_with_data(b"abcd");
        file.seek(SeekFrom::Start(2)).unwrap();
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        // SAFETY: this test owns the shared open file description; the flag
        // changes occur between operations, never concurrently with a write.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_APPEND) },
            0
        );
        let written = d.write_at(0, b"X");
        assert_eq!(
            (
                written,
                file.metadata().unwrap().len(),
                d.next_tag,
                d.queue_processed()
            ),
            (
                Err(UblkIoUringDispatcherError::InvalidDescriptor),
                4,
                0,
                false
            )
        );
        let mut actual = [0; 4];
        assert_eq!(d.read_at(0, &mut actual).unwrap(), 4);
        assert_eq!(&actual, b"abcd");
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags) },
            0
        );
        assert_eq!(d.write_at(1, b"Z").unwrap(), 1);
        file.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(
            (
                actual,
                file.stream_position().unwrap(),
                file.metadata().unwrap().len()
            ),
            (*b"aZcd", 2, 4)
        );
    }

    #[test]
    fn backing_mode_rejects_append_before_zero_filling() {
        use std::os::unix::fs::FileExt;
        let temp = tempfile::NamedTempFile::new().unwrap();
        temp.as_file().write_all_at(b"abcd", 0).unwrap();
        let append = std::fs::OpenOptions::new()
            .append(true)
            .open(temp.path())
            .unwrap();
        let d = UblkIoUringDispatcher::new(append.as_fd()).unwrap();
        assert_eq!(
            d.zero_fill_at(1, 2),
            Err(UblkIoUringDispatcherError::InvalidDescriptor)
        );
        assert_eq!(
            (d.next_tag, d.inflight_count(), d.queue_processed()),
            (0, 0, false)
        );
        assert_eq!(temp.as_file().metadata().unwrap().len(), 4);
        let mut actual = [0; 4];
        temp.as_file().read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(&actual, b"abcd");
    }

    #[test]
    fn backing_mode_refuses_read_only_before_allocating_a_tag() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let ro = std::fs::File::open(temp.path()).unwrap();
        let mut d = UblkIoUringDispatcher::new(ro.as_fd()).unwrap();
        let error = UblkIoUringDispatcherError::BackingStoreError(-libc::EBADF);
        assert_eq!(d.write_at(0, b"X"), Err(error));
        assert_eq!((d.next_tag, d.inflight_count(), d.error_ops), (0, 0, 0));
    }

    #[test]
    fn positional_sqe_length_is_exact_or_refused() {
        let last = i64::MAX as u64;
        let limit = u32::MAX as usize;
        let denied = Err(UblkIoUringDispatcherError::InvalidDescriptor);
        assert_eq!(positional_data::length(last, 0), Ok(0));
        assert_eq!(positional_data::length(last + 1, 0), denied);
        assert_eq!(
            positional_data::length(last - u64::from(u32::MAX), limit),
            Ok(u32::MAX)
        );
        assert_eq!(
            positional_data::length(last - u64::from(u32::MAX) + 1, limit),
            denied
        );
        if let Some(too_long) = limit.checked_add(1) {
            assert_eq!(positional_data::length(0, too_long), denied);
        }
    }

    #[test]
    fn positional_backing_never_uses_the_shared_file_cursor() {
        use std::io::{Seek, SeekFrom};
        use std::os::unix::fs::FileExt;
        let mut file = create_tempfile_with_data(b"abcdef");
        file.seek(SeekFrom::Start(2)).unwrap();
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        let denied = Err(UblkIoUringDispatcherError::InvalidDescriptor);
        let mut dst = [0x5a];
        let read = d.read_at(u64::MAX, &mut dst);
        let write = d.write_at(u64::MAX, b"!");
        let mut contents = [0; 6];
        file.read_exact_at(&mut contents, 0).unwrap();
        assert_eq!(
            (read, write, dst, file.stream_position().unwrap(), contents),
            (denied, denied, [0x5a], 2, *b"abcdef")
        );
        assert_eq!(
            (d.next_tag, d.inflight_count(), d.queue_processed()),
            (0, 0, false)
        );
        assert_eq!(d.read_at(i64::MAX as u64, &mut dst), denied);
        assert_eq!(d.write_at(i64::MAX as u64, b"!"), denied);
        assert_eq!(d.read_at(2, &mut []).unwrap(), 0);
        assert_eq!(d.write_at(2, &[]).unwrap(), 0);
        let mut tail = [0xa6; 2];
        assert_eq!(d.read_at(5, &mut tail).unwrap(), 1);
        assert_eq!(tail, [b'f', 0xa6]);
        assert_eq!(d.write_at(0, b"AB").unwrap(), 2);
        file.read_exact_at(&mut contents, 0).unwrap();
        assert_eq!((file.stream_position().unwrap(), contents), (2, *b"ABcdef"));
    }

    #[test]
    fn read_at_returns_correct_data() {
        let data: Vec<u8> = (0..4096u16).map(|i| (i % 256) as u8).collect();
        let file = create_tempfile_with_data(&data);
        let mut dispatcher = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

        let mut buf = vec![0u8; 512];
        let bytes = dispatcher.read_at(1024, &mut buf).expect("read_at");

        assert_eq!(bytes, 512);
        assert_eq!(&buf[..], &data[1024..1024 + 512]);
        assert_eq!(dispatcher.read_ops, 1);
        assert_eq!(dispatcher.completed_ops, 1);
        assert_eq!(dispatcher.bytes_read, 512);
    }

    #[test]
    fn write_at_then_read_at_roundtrip() {
        let data = vec![0u8; 8192];
        let file = create_tempfile_with_data(&data);
        let mut dispatcher = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

        let payload: Vec<u8> = (0..1024u16).map(|i| (i % 256) as u8).collect();
        let written = dispatcher.write_at(2048, &payload).expect("write_at");
        assert_eq!(written, 1024);
        assert_eq!(dispatcher.write_ops, 1);
        assert_eq!(dispatcher.completed_ops, 1);
        assert_eq!(dispatcher.bytes_written, 1024);

        // Sync to ensure durability before reading.
        dispatcher.flush().expect("flush");
        assert_eq!(dispatcher.flush_ops, 1);

        let mut buf = vec![0u8; 1024];
        let read = dispatcher.read_at(2048, &mut buf).expect("read_at");
        assert_eq!(read, 1024);
        assert_eq!(&buf[..], &payload[..]);
        assert_eq!(dispatcher.read_ops, 1);
        assert_eq!(dispatcher.completed_ops, 3);
    }

    #[test]
    fn flush_completes_successfully() {
        let data = vec![0u8; 4096];
        let file = create_tempfile_with_data(&data);
        let mut dispatcher = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

        dispatcher.flush().expect("flush");
        assert_eq!(dispatcher.flush_ops, 1);
        assert_eq!(dispatcher.completed_ops, 1);
    }

    #[test]
    fn blocking_write_flush_and_read_preserve_bytes() {
        let data = vec![0u8; 16384];
        let file = create_tempfile_with_data(&data);
        let mut dispatcher = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

        let write_payload: Vec<u8> = (0..1024u16).map(|i| i as u8).collect();
        let mut read_buf = vec![0u8; 1024];

        // Use blocking path: write, flush, then read for deterministic ordering.
        dispatcher.write_at(0, &write_payload).expect("write_at");
        dispatcher.flush().expect("flush");
        let read_bytes = dispatcher.read_at(0, &mut read_buf).expect("read_at");

        assert_eq!(read_bytes, 1024);
        assert_eq!(&read_buf[..], &write_payload[..]);
        assert_eq!(dispatcher.completed_ops, 3);
        assert_eq!(dispatcher.write_ops, 1);
        assert_eq!(dispatcher.flush_ops, 1);
        assert_eq!(dispatcher.read_ops, 1);
    }

    fn check_keep_size_fallback(op: InflightOp, offset: u64, length: u64) {
        use std::os::unix::fs::FileExt;
        let mut expected = vec![0xa7; 70009];
        let file = create_tempfile_with_data(&expected);
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        let mode = libc::FALLOC_FL_KEEP_SIZE
            | match op {
                InflightOp::Discard => libc::FALLOC_FL_PUNCH_HOLE,
                InflightOp::WriteZeroes => libc::FALLOC_FL_ZERO_RANGE,
                _ => unreachable!(),
            };
        // Add an unsupported mode bit to force Linux to refuse fallocate on
        // this disposable file. Verify the setup before exercising the fallback.
        let unsupported = mode | (1 << 30);
        // SAFETY: the test holds the live file descriptor and passes integer arguments only.
        let rc = unsafe { libc::fallocate(file.as_raw_fd(), unsupported, 7, 1) };
        assert_eq!(rc, -1);
        assert!(UblkIoUringDispatcher::can_zero_fill_after_fallocate_errno(
            std::io::Error::last_os_error().raw_os_error().unwrap()
        ));
        d.fallocate_or_zero_fill(op, offset, length, unsupported)
            .unwrap();
        assert_eq!(file.metadata().unwrap().len(), expected.len() as u64);
        // Compute the byte oracle independently of the generated span.
        for (i, b) in expected.iter_mut().enumerate() {
            if (offset..offset + length).contains(&(i as u64)) {
                *b = 0;
            }
        }
        let mut actual = vec![0; expected.len()];
        file.read_exact_at(&mut actual, 0).unwrap();
        assert!(actual == expected, "wrong visible bytes after fallback");
        assert_eq!(
            (d.discard_ops, d.write_zeroes_ops, d.completed_ops),
            (
                u64::from(matches!(op, InflightOp::Discard)),
                u64::from(matches!(op, InflightOp::WriteZeroes)),
                1
            )
        );
    }

    #[test]
    fn keep_size_fallback_discard_across_and_past_eof() {
        check_keep_size_fallback(InflightOp::Discard, 7, 80000);
        check_keep_size_fallback(InflightOp::Discard, 100000, 128);
    }

    #[test]
    fn keep_size_fallback_write_zeroes_past_and_across_eof() {
        check_keep_size_fallback(InflightOp::WriteZeroes, 100000, 128);
        check_keep_size_fallback(InflightOp::WriteZeroes, 7, 80000);
    }

    #[test]
    fn mutation_span_accepts_signed_end_without_narrowing_to_data_length() {
        let max = i64::MAX as u64;
        let denied = Err(UblkIoUringDispatcherError::InvalidDescriptor);
        assert_eq!(positional_data::mutation(max - 1, 1), Ok(()));
        assert_eq!(positional_data::mutation(0, max), Ok(()));
        assert_eq!(positional_data::mutation(max - 1, 2), denied);
        assert_eq!(positional_data::mutation(0, 0), denied);
        assert_eq!(positional_data::mutation(u64::MAX, u64::MAX), denied);
    }

    #[test]
    fn mutation_span_blocking_refusals_leave_the_file_untouched() {
        let payload = *b"unchanged";
        let file = create_tempfile_with_data(&payload);
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        let denied = Err(UblkIoUringDispatcherError::InvalidDescriptor);
        let max = i64::MAX as u64;
        for (off, len) in [(0, 0), (max, 1), (max - 1, 2), (0, max + 1), (u64::MAX, 2)] {
            assert_eq!(d.discard_at(off, len), denied);
            assert_eq!(d.write_zeroes_at(off, len), denied);
        }
        assert_eq!(
            (
                d.discard_ops,
                d.write_zeroes_ops,
                d.completed_ops,
                d.error_ops
            ),
            (0, 0, 0, 0)
        );
        let mut actual = [0; 9];
        file.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, payload);
        assert_eq!(file.metadata().unwrap().len(), payload.len() as u64);
    }

    #[test]
    fn mutation_span_queued_refusals_preserve_a_pending_flush() {
        let file = create_tempfile_with_data(b"kept");
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        let tag = d.submit_flush().unwrap();
        let next = d.next_tag;
        let denied = Err(UblkIoUringDispatcherError::InvalidDescriptor);
        let max = i64::MAX as u64;
        for (off, len) in [(max, 1), (max - 1, 2), (0, 0), (0, max + 1), (u64::MAX, 2)] {
            assert_eq!(d.submit_discard(off, len), denied);
            assert_eq!(d.submit_write_zeroes(off, len), denied);
        }
        assert_eq!(
            (d.next_tag, d.inflight_count(), d.completed_ops, d.error_ops),
            (next, 1, 0, 0)
        );
        assert_eq!(d.submit_and_wait(1).unwrap(), 1);
        assert_eq!(
            d.reap_completions(),
            [UblkIoCompletionResult::Flush { tag }]
        );
    }

    #[test]
    fn discard_and_write_zeroes_complete_without_error() {
        let data = vec![0x5au8; 16384];
        let file = create_tempfile_with_data(&data);
        let mut dispatcher = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

        dispatcher.discard_at(0, 4096).expect("discard_at");
        assert_eq!(dispatcher.discard_ops, 1);

        dispatcher
            .write_zeroes_at(4096, 4096)
            .expect("write_zeroes_at");
        assert_eq!(dispatcher.write_zeroes_ops, 1);
        assert_eq!(dispatcher.completed_ops, 2);

        let mut buf = vec![0u8; 12288];
        dispatcher.read_at(0, &mut buf).expect("read_at");
        assert_eq!(&buf[..8192], vec![0u8; 8192]);
        assert_eq!(&buf[8192..], vec![0x5au8; 4096]);
    }

    #[test]
    fn backing_result_separates_short_data_from_impossible_counts() {
        let file = tempfile::tempfile().unwrap();
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        let tag = u64::MAX;
        for op in [InflightOp::Read(8), InflightOp::Write(8)] {
            for (raw, bytes) in [
                (0, Ok(0)),
                (7, Ok(7)),
                (8, Ok(8)),
                (9, Err(-libc::EIO)),
                (-libc::ENOSPC, Err(-libc::ENOSPC)),
                (i32::MIN, Err(-libc::EIO)),
            ] {
                assert!(d.inflight.insert(tag, op).is_none());
                let receipt = d.record_cqe(tag, raw).unwrap();
                assert_eq!(receipt.tag(), tag);
                assert_eq!(receipt.into_bytes().map_err(|e| e.linux_errno()), bytes);
            }
        }
        assert_eq!(
            (d.bytes_read, d.bytes_written, d.completed_ops, d.error_ops),
            (15, 15, 6, 6)
        );
    }

    #[test]
    fn backing_result_preserves_wide_tag_when_kernel_reaps_flush() {
        let file = tempfile::tempfile().unwrap();
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        d.next_tag = 0x1_0007;
        let tag = d.submit_flush().unwrap();
        assert_eq!(tag, 0x1_0007);
        d.submit_and_wait(1).unwrap();
        assert_eq!(
            d.reap_completions(),
            [UblkIoCompletionResult::Flush { tag }]
        );
    }

    #[test]
    fn backing_result_rejects_nonzero_control_without_counting_success() {
        let file = tempfile::tempfile().unwrap();
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        let tag = 0x1_0007;
        for op in [
            InflightOp::Fsync,
            InflightOp::Discard,
            InflightOp::WriteZeroes,
        ] {
            assert!(d.inflight.insert(tag, op).is_none());
            // Inject at the receipt decoder; no kernel SQE was issued here.
            assert_eq!(d.record_cqe(7, 0), None);
            let receipt = d.record_cqe(tag, 1).unwrap();
            assert_eq!(
                receipt,
                UblkIoCompletionResult::Error {
                    tag,
                    errno: libc::EIO
                }
            );
            assert_eq!(receipt.into_bytes().unwrap_err().linux_errno(), -libc::EIO);
            assert!(d.record_cqe(tag, 0).is_none());
        }
        assert_eq!(
            (
                d.completed_ops,
                d.flush_ops,
                d.discard_ops,
                d.write_zeroes_ops,
                d.error_ops
            ),
            (0, 0, 0, 0, 3)
        );
        assert!(d.queue_processed());
    }

    #[test]
    fn wrapped_backing_tag_preserves_unreaped_owner() {
        use std::os::unix::fs::FileExt;
        let file = tempfile::tempfile().unwrap();
        let payload = [0x5a; 4096];
        file.write_all_at(&payload, 0).unwrap();
        let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
        assert_eq!(d.submit_flush().unwrap(), 0);
        // Move only the cursor. Keep tag zero in the real ring until after wrap.
        d.next_tag = u64::MAX;
        assert_eq!(d.submit_flush().unwrap(), u64::MAX);
        assert_eq!(d.next_tag, 0);
        for ready in [false, true] {
            if ready {
                d.submit_and_wait(2).unwrap();
            }
            assert_eq!(
                d.submit_write_zeroes(0, 4096),
                Err(UblkIoUringDispatcherError::OutstandingRequests)
            );
            assert_eq!(d.inflight_count(), 2);
        }
        let mut receipts = d.reap_completions();
        receipts.sort_by_key(|r| r.tag());
        assert_eq!(
            receipts,
            [
                UblkIoCompletionResult::Flush { tag: 0 },
                UblkIoCompletionResult::Flush { tag: u64::MAX }
            ]
        );
        assert_eq!(d.inflight_count(), 0);
        // Reusing the retired tag is safe. No refused write-zeroes was queued.
        assert_eq!(d.submit_flush().unwrap(), 0);
        d.submit_and_wait(1).unwrap();
        assert_eq!(
            d.reap_completions(),
            [UblkIoCompletionResult::Flush { tag: 0 }]
        );
        assert_eq!((d.flush_ops, d.write_zeroes_ops, d.error_ops), (3, 0, 0));
        let mut actual = [0; 4096];
        file.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, payload);
    }

    #[test]
    fn submission_queue_full_after_capacity() {
        let data = vec![0u8; 4096];
        let file = create_tempfile_with_data(&data);
        let mut dispatcher = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

        // Push SQEs without submitting to fill the SQ.
        let mut full_err = false;
        for _ in 0..=UBLK_IO_URING_DISPATCH_RING_ENTRIES {
            match dispatcher.submit_flush() {
                Ok(_) => {}
                Err(UblkIoUringDispatcherError::SubmissionQueueFull) => {
                    full_err = true;
                    break;
                }
                Err(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert!(full_err, "expected SubmissionQueueFull after filling ring");
    }
}
