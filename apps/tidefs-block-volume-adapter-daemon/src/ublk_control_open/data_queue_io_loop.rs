// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use tidefs_block_volume_adapter_ublk_control_runtime::{
    issue_try_stop_dev, UblkControlStopDevError, UblkControlStopDevOutcome,
};
use tidefs_ublk_abi::{UblkFeatureFlags, UblkSrvIoDesc};

use super::QueueWaker;
use tidefs_block_volume_adapter_ublk_control_runtime::queue_wake::QueueWakePoll;

use crate::storage_backend::BlockVolumeStorageBackend;
use crate::ublk_completion::{UblkCompletionOperationKind, UblkCompletionTrace};
use crate::ublk_io_uring::UblkIoUringDispatcher;
use tidefs_block_volume_adapter_core::{
    BlockVolumeCompletionClass, BlockVolumeFileImage, BlockVolumeFileImageError,
    BlockVolumeGeometryRecord,
};
use tidefs_ublk_abi::{
    UBLK_IO_OP_DISCARD, UBLK_IO_OP_FLUSH, UBLK_IO_OP_READ, UBLK_IO_OP_WRITE,
    UBLK_IO_OP_WRITE_ZEROES, UBLK_IO_RES_OK,
};

use tidefs_block_volume_adapter_ublk_control_runtime::{
    block_sysfs::{self, UblkDiskIncarnation},
    fixed_receipt::FixedDeviceReceipt,
};
pub enum PoolUblkDisk<'a> {
    Recover(&'a UblkDiskIncarnation),
    Publish(PublishUblkDisk<'a>),
}

pub struct PublishUblkDisk<'a> {
    /// Pool startup records this token before any slot can be allocated.
    pub slot: tidefs_block_volume_adapter_ublk_control_runtime::control_slot_guard::PendingUblkSlot,
    pub publish: &'a mut dyn FnMut(UblkDiskIncarnation) -> io::Result<()>,
    /// Set only when publication failed before serving and Linux removed the device.
    pub unpublished_removed: &'a mut bool,
}
type Notify<'a> = &'a mut dyn FnMut(FixedDeviceReceipt) -> io::Result<()>;
struct UblkDataQueueIoLoopConfig<'a, 'attempt> {
    allocation_attempted: Option<&'attempt mut bool>,
    ready: Option<Notify<'a>>,
    serving: Option<&'a mut dyn FnMut(u32)>,
    export_requests: Option<mpsc::Receiver<StandaloneExportRequest>>,
    stop_requested: Option<Arc<AtomicBool>>,
    close_waker: Option<&'a QueueWaker>,
    shutdown_needs_safe_stop: bool,
    publish_disk: Option<PublishUblkDisk<'a>>,
    require_no_openers: bool,
    owned_fresh_slot: bool,
    initial_probe_blocks: Option<usize>,
    reconnect_device: Option<&'a UblkDiskIncarnation>,
    max_iterations: Option<u32>,
    shutdown: Option<Arc<AtomicBool>>,
    io_uring_enabled: bool,
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
}

const fn should_issue_fresh_device_setup(from_reconnect: bool) -> bool {
    !from_reconnect
}

fn completed_read_payload<'a>(
    read_buf: &'a [u8],
    entry: &DataQueueWorkerResultEntry,
) -> Result<&'a [u8], DataQueueWorkerError> {
    if entry.byte_count > read_buf.len() {
        return Err(DataQueueWorkerError::PayloadBufferTooShort);
    }
    Ok(&read_buf[..entry.byte_count])
}

// A short user-copy read is a failed write, not a zero-filled suffix.
fn read_write_payload(
    runtime: &tidefs_block_volume_adapter_ublk_control_runtime::UblkDataQueueRuntime,
    q: u16,
    tag: u16,
    buf: &mut [u8],
) -> io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    match runtime.read_data_at(q, tag, buf)? {
        n if n == buf.len() => Ok(()),
        _ => Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
    }
}

fn complete_read_data_queue_write(
    data_queue_runtime: &tidefs_block_volume_adapter_ublk_control_runtime::UblkDataQueueRuntime,
    q_id: u16,
    tag: u16,
    read_buf: &[u8],
    entry: DataQueueWorkerResultEntry,
) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
    let payload = completed_read_payload(read_buf, &entry)?;
    write_read_delivery(payload, |bytes| data_queue_runtime.write_data_at(q_id, tag, bytes))?;
    Ok(entry)
}

fn write_read_delivery(payload: &[u8], write: impl FnOnce(&[u8]) -> io::Result<usize>)
    -> Result<(), DataQueueWorkerError>
{
    match write(payload) {
        Ok(written) if written == payload.len() => Ok(()),
        Ok(_) | Err(_) => Err(DataQueueWorkerError::BackingStoreError(-libc::EIO)),
    }
}

fn transfer_scratch<'a>(
    scratch: &'a mut Vec<u8>,
    worker: &DataQueueWorker,
    desc: &UblkSrvIoDesc,
    limit: u32,
) -> Result<&'a mut [u8], DataQueueWorkerError> {
    let len = worker.transfer_buffer_len(desc, limit)?;
    if len > scratch.len() {
        scratch
            .try_reserve_exact(len - scratch.len())
            .map_err(|_| DataQueueWorkerError::BackingStoreError(-libc::ENOMEM))?;
        scratch.resize(len, 0);
    }
    Ok(&mut scratch[..len])
}

fn dispatch_queued_request(
    runtime: &tidefs_block_volume_adapter_ublk_control_runtime::UblkDataQueueRuntime,
    worker: &mut DataQueueWorker,
    backend: &mut dyn BlockVolumeStorageBackend,
    dispatcher: Option<&mut UblkIoUringDispatcher>,
    (queue, tag, desc): (u16, u16, &UblkSrvIoDesc),
    max_payload_bytes: u32,
    scratch: &mut Vec<u8>,
) -> Result<DataQueueWorkerResultEntry, DataQueueWorkerError> {
    let op = desc.op();
    if op == UBLK_IO_OP_READ && dispatcher.is_none() {
        // Use the backend's exact Vec as the source of the synchronous
        // kernel transfer. No intermediate queue scratch or second copy.
        return worker.dispatch_read(backend, tag, desc, Some(max_payload_bytes), |payload| {
            write_read_delivery(payload, |bytes| runtime.write_data_at(queue, tag, bytes))
        });
    }
    let dispatch = |worker: &mut DataQueueWorker, read: Option<&mut [u8]>, write: Option<&[u8]>| {
        if let Some(dispatcher) = dispatcher {
            if matches!(
                op,
                UBLK_IO_OP_READ
                    | UBLK_IO_OP_WRITE
                    | UBLK_IO_OP_FLUSH
                    | UBLK_IO_OP_DISCARD
                    | UBLK_IO_OP_WRITE_ZEROES
            ) {
                return worker.process_one_io_uring(dispatcher, tag, desc, read, write);
            }
        }
        worker.process_one_with_buffers(backend, tag, desc, read, write)
    };
    match op {
        UBLK_IO_OP_READ => {
            let buf = transfer_scratch(scratch, worker, desc, max_payload_bytes)?;
            let entry = dispatch(worker, Some(buf), None)?;
            if entry.completion_class == BlockVolumeCompletionClass::Completed {
                complete_read_data_queue_write(runtime, queue, tag, buf, entry)
            } else {
                Ok(entry)
            }
        }
        UBLK_IO_OP_WRITE => {
            let buf = transfer_scratch(scratch, worker, desc, max_payload_bytes)?;
            read_write_payload(runtime, queue, tag, buf)
                .map_err(|_| DataQueueWorkerError::BackingStoreError(-libc::EIO))?;
            dispatch(worker, None, Some(buf))
        }
        _ => dispatch(worker, None, None),
    }
}

const UBLK_DATA_QUEUE_SHUTDOWN_POLL: Duration = Duration::from_millis(100);
const ASYNC_STOP_RETRY: Duration = Duration::from_secs(1);

// A FETCH or COMMIT_AND_FETCH submission owns one counter slot until its
// CQE is consumed, including cancellation during STOP_DEV.
fn pop_data_cqe(
    runtime: &mut tidefs_block_volume_adapter_ublk_control_runtime::UblkDataQueueRuntime,
) -> Option<io_uring::cqueue::Entry> {
    let cqe = runtime.ring_mut().completion().next()?;
    let u = cqe.user_data();
    if is_fetch_req_user_data(u) || is_commit_and_fetch_user_data(u) {
        runtime.in_flight_counter().decrement();
    }
    Some(cqe)
}

// A timeout completes an empty poll. An interrupted wait still permits
// draining real CQEs but cannot certify a completed idle observation.
fn poll_data_queue(
    runtime: &mut tidefs_block_volume_adapter_ublk_control_runtime::UblkDataQueueRuntime,
) -> io::Result<bool> {
    let ts = io_uring::types::Timespec::from(UBLK_DATA_QUEUE_SHUTDOWN_POLL);
    let args = io_uring::types::SubmitArgs::new().timespec(&ts);
    poll_budget::poll_completed(runtime.ring_mut().submitter().submit_with_args(1, &args))
}

// Opening a block device can wait on partition I/O. Keep draining
// driver tags without dispatching more storage work while the stop task runs.
fn stop_and_retire_tags(
    control: std::os::fd::BorrowedFd<'_>,
    id: u32,
    runtime: &mut tidefs_block_volume_adapter_ublk_control_runtime::UblkDataQueueRuntime,
    queues: u16,
    depth: u16,
    safe_stop_deadline: Option<Instant>,
) -> io::Result<()> {
    std::thread::scope(|scope| {
        let stop = scope.spawn(move || {
            let input = UblkControlStopDevInput::from_kernel_dev_id(id);
            let Some(deadline) = safe_stop_deadline else {
                return issue_stop_dev(control, input)
                    .map(|_| ())
                    .map_err(|e| io::Error::other(format!("STOP_DEV: {e:?}")));
            };
            while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                match issue_try_stop_dev(control, input) {
                    Ok(_) => return Ok(()),
                    Err(UblkControlStopDevError::UblkCommandErrno(libc::EBUSY)) => {
                        std::thread::sleep(remaining.min(UBLK_DATA_QUEUE_SHUTDOWN_POLL));
                    }
                    Err(e) => return Err(io::Error::other(format!("TRY_STOP_DEV: {e:?}"))),
                }
            }
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Linux block openers prevented TRY_STOP_DEV",
            ))
        });
        while !stop.is_finished() {
            poll_data_queue(runtime)?;
            while let Some(cqe) = pop_data_cqe(runtime) {
                if cqe.result() < 0 {
                    continue;
                }
                let u = cqe.user_data();
                let (q_id, tag) = if is_fetch_req_user_data(u) {
                    decode_fetch_req_user_data(u)
                } else if is_commit_and_fetch_user_data(u) {
                    decode_commit_and_fetch_user_data(u)
                } else {
                    continue;
                };
                let command = UblkDataQueueCommitAndFetchInput {
                    q_id,
                    tag,
                    nr_hw_queues: queues,
                    queue_depth: depth,
                    result: -libc::ENODEV,
                    addr_or_zone_append_lba: 0,
                };
                let ready = UblkDataQueueCommitAndFetchReadiness {
                    data_queue_runtime_live: true,
                    fetched_request_available: true,
                    completion_result_ready: true,
                };
                submit_runtime_commit_and_fetch_without_wait(runtime, command, ready)
                    .map_err(|e| io::Error::other(format!("retire stopped disk tag: {e:?}")))?;
            }
        }
        stop.join()
            .map_err(|_| io::Error::other("ublk stop task failed"))?
    })
}

/// One operator request, answered by the serving queue after the kernel
/// decides whether the exact attached disk can be stopped.
pub type StandaloneExportRequest = mpsc::Sender<io::Result<()>>;

struct StandaloneStop {
    request: Option<StandaloneExportRequest>,
    worker: std::thread::JoinHandle<Result<UblkControlStopDevOutcome, UblkControlStopDevError>>,
    ready: Option<Arc<AtomicBool>>,
}

impl StandaloneStop {
    fn start(
        control: &std::fs::File,
        id: u32,
        request: Option<&StandaloneExportRequest>,
        waker: Option<&QueueWaker>,
    ) -> io::Result<Self> {
        let control = control.try_clone()?;
        let completion = waker.cloned().map(|waker| (waker, Arc::new(AtomicBool::new(false))));
        let ready = completion.as_ref().map(|(_, ready)| Arc::clone(ready));
        let worker = std::thread::Builder::new()
            .name("tidefs-ublk-try-stop".into())
            .spawn(move || {
                let result = issue_try_stop_dev(
                    control.as_fd(),
                    UblkControlStopDevInput::from_kernel_dev_id(id),
                );
                if let Some((waker, ready)) = completion {
                    // The outcome is decided. The queue may now join even
                    // if the thread has not exited when its poll wakes.
                    ready.store(true, Ordering::Release);
                    waker.notify();
                }
                result
            })?;
        Ok(Self { request: request.cloned(), worker, ready })
    }

    fn is_ready(&self) -> bool {
        self.ready.as_ref().is_some_and(|ready| ready.load(Ordering::Acquire))
            || self.worker.is_finished()
    }

    fn complete(self) -> (Option<StandaloneExportRequest>, io::Result<()>) {
        let result = match self.worker.join() {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(UblkControlStopDevError::UblkCommandErrno(errno))) => {
                Err(io::Error::from_raw_os_error(errno))
            }
            Ok(Err(error)) => Err(io::Error::other(format!("TRY_STOP_DEV: {error:?}"))),
            Err(_) => Err(io::Error::other("TRY_STOP_DEV worker failed")),
        };
        (self.request, result)
    }
}

pub fn run_ublk_live_device(
    reconnect_device: Option<&UblkDiskIncarnation>,
    backend: &mut dyn BlockVolumeStorageBackend,
    shutdown: Arc<AtomicBool>,
    io_uring_enabled: bool,
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
) -> Result<UblkDataQueueIoLoopReport, AppError> {
    run_serving_ublk_device(
        reconnect_device.map(PoolUblkDisk::Recover),
        false,
        None,
        backend,
        shutdown,
        None,
        None,
        None,
        false,
        None,
        io_uring_enabled,
        nr_hw_queues,
        queue_depth,
        drain_deadline_secs,
    )?
    .require_clean_close(backend.is_read_only())
}

/// Serve a canonical member on a new disk; reopen it from media after owner loss.
pub fn run_canonical_ublk_device(
    backend: &mut crate::storage_backend::CanonicalVolumeBackend,
    shutdown: Arc<AtomicBool>,
    queue_depth: u16,
    drain_deadline_secs: u64,
    serving: Option<&mut dyn FnMut(u32)>,
) -> Result<UblkDataQueueIoLoopReport, AppError> {
    run_serving_ublk_device(
        None,
        true,
        None,
        backend,
        shutdown,
        None,
        None,
        None,
        false,
        serving,
        false,
        1,
        queue_depth,
        drain_deadline_secs,
    )?
    .require_clean_close(backend.is_read_only())
}

/// Failure to attach, distinguished by whether the Pool owes a carrier drain.
pub enum NamedUblkError {
    /// Fresh allocation was refused or the slot was removed without submitting START.
    StartupRefused(AppError),
    /// A carrier failed, or startup did not prove that the slot was safely removed.
    Carrier(AppError),
}

/// A named volume attached to an existing owner has no same-disk recovery route.
pub fn run_attached_ublk_device(
    backend: &mut dyn BlockVolumeStorageBackend,
    shutdown: Arc<AtomicBool>,
    stop_requests: mpsc::Receiver<StandaloneExportRequest>,
    client_disconnected: Arc<AtomicBool>,
    close_waker: Option<&QueueWaker>,
    shutdown_needs_safe_stop: bool,
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
    serving: &mut dyn FnMut(u32),
) -> Result<UblkDataQueueIoLoopReport, NamedUblkError> {
    let report = run_serving_ublk_device(
        None,
        true,
        None,
        backend,
        shutdown,
        Some(stop_requests),
        Some(client_disconnected),
        close_waker,
        shutdown_needs_safe_stop,
        Some(serving),
        false,
        nr_hw_queues,
        queue_depth,
        drain_deadline_secs,
    )
    .map_err(NamedUblkError::Carrier)?;
    finish_named_device(report, backend.is_read_only(), true)
}

pub fn run_standalone_ublk_device<'a>(
    disk: PoolUblkDisk<'a>,
    backend: &mut dyn BlockVolumeStorageBackend,
    shutdown: Arc<AtomicBool>,
    export_requests: mpsc::Receiver<StandaloneExportRequest>,
    signal_requested: Arc<AtomicBool>,
    close_waker: Option<&'a QueueWaker>,
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
    serving: &'a mut dyn FnMut(u32),
) -> Result<UblkDataQueueIoLoopReport, NamedUblkError> {
    let fresh_slot = matches!(&disk, PoolUblkDisk::Publish(_));
    let mut allocation_attempted = false;
    let result = run_serving_ublk_device(
        Some(disk),
        false,
        Some(&mut allocation_attempted),
        backend,
        shutdown,
        Some(export_requests),
        Some(signal_requested),
        close_waker,
        true,
        Some(serving),
        false,
        nr_hw_queues,
        queue_depth,
        drain_deadline_secs,
    );
    // The producer marks the boundary before it can allocate. A missing
    // success report after that boundary proves nothing.
    let before_allocation = fresh_slot && !allocation_attempted;
    match result {
        Err(error) if before_allocation => Err(NamedUblkError::StartupRefused(error)),
        Err(error) => Err(NamedUblkError::Carrier(error)),
        Ok(mut report) => {
            report.fresh_allocation_refused |= before_allocation;
            finish_named_device(report, backend.is_read_only(), fresh_slot)
        }
    }
}

fn finish_named_device(
    report: UblkDataQueueIoLoopReport,
    read_only: bool,
    fresh_slot: bool,
) -> Result<UblkDataQueueIoLoopReport, NamedUblkError> {
    if fresh_slot
        && !report.start_dev_uring_cmd_attempted
        && (report.fresh_allocation_refused
            || (report.ublk_device_pair_created && report.ublk_device_pair_deleted))
    {
        return Err(NamedUblkError::StartupRefused(AppError::new(report.failure_detail())));
    }
    report.require_clean_close(read_only).map_err(NamedUblkError::Carrier)
}

#[allow(clippy::too_many_arguments)]
fn run_serving_ublk_device<'a>(
    disk: Option<PoolUblkDisk<'a>>,
    owned_fresh_slot: bool,
    allocation_attempted: Option<&mut bool>,
    backend: &mut dyn BlockVolumeStorageBackend,
    shutdown: Arc<AtomicBool>,
    export_requests: Option<mpsc::Receiver<StandaloneExportRequest>>,
    stop_requested: Option<Arc<AtomicBool>>,
    close_waker: Option<&'a QueueWaker>,
    shutdown_needs_safe_stop: bool,
    serving: Option<&'a mut dyn FnMut(u32)>,
    io_uring_enabled: bool,
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
) -> Result<UblkDataQueueIoLoopReport, AppError> {
    let (reconnect_device, publish_disk) = match disk {
        Some(PoolUblkDisk::Recover(disk)) => (Some(disk), None),
        Some(PoolUblkDisk::Publish(publish)) => (None, Some(publish)),
        None => (None, None),
    };
    run_ublk_data_queue_io_loop_impl(
        backend,
        UblkDataQueueIoLoopConfig {
            allocation_attempted,
            ready: None,
            serving,
            export_requests,
            stop_requested,
            close_waker,
            shutdown_needs_safe_stop,
            publish_disk,
            require_no_openers: false,
            owned_fresh_slot,
            initial_probe_blocks: None,
            reconnect_device,
            max_iterations: None,
            shutdown: Some(shutdown),
            io_uring_enabled,
            nr_hw_queues,
            queue_depth,
            drain_deadline_secs,
        },
    )
}

/// Serve a fresh delegated disk; a successful close requires no retained Linux openers.
#[cfg(feature = "delegated-volume")]
pub(crate) fn run_delegated_ublk_device(
    backend: &mut dyn BlockVolumeStorageBackend,
    shutdown: Arc<AtomicBool>,
    ready: Option<Notify<'_>>,
    allocation_attempted: Option<&mut bool>,
) -> Result<(), AppError> {
    if backend.fresh_only_max_io().is_none() {
        return Err(AppError::new("delegated block device must be fresh-only"));
    }
    let report = run_ublk_data_queue_io_loop_impl(
        backend,
        UblkDataQueueIoLoopConfig {
            allocation_attempted,
            ready,
            serving: None,
            export_requests: None,
            stop_requested: None,
            close_waker: None,
            shutdown_needs_safe_stop: false,
            publish_disk: None,
            require_no_openers: true,
            owned_fresh_slot: false,
            initial_probe_blocks: None,
            reconnect_device: None,
            max_iterations: None,
            shutdown: Some(shutdown),
            io_uring_enabled: false,
            nr_hw_queues: 1,
            queue_depth: 1,
            drain_deadline_secs: 30,
        },
    )?;
    report
        .clean_close_result(backend.is_read_only())
        .map_err(AppError::new)
}

/// Run one private read-only probe; the observer opens the checked disk on a
/// separate thread so the queue owner can service the partition scan and read.
pub(crate) fn inspect_read_only_image<T: Send>(
    image: BlockVolumeFileImage,
    initial_probe_blocks: Option<usize>,
    inspect: impl FnOnce(&std::fs::File, &FixedDeviceReceipt) -> io::Result<T> + Send,
) -> Result<(T, UblkDataQueueIoLoopReport), AppError> {
    if !image.is_read_only() {
        return Err(AppError::new("read-only probe requires a read-only backing"));
    }
    inspect_private_image(image, initial_probe_blocks, inspect)
}

/// The observer receives only a checked descriptor, with the same access as the
/// private image. The queue stays live until the observer releases that descriptor.
pub(super) fn inspect_private_image<T: Send>(
    mut image: BlockVolumeFileImage,
    initial_probe_blocks: Option<usize>,
    inspect: impl FnOnce(&std::fs::File, &FixedDeviceReceipt) -> io::Result<T> + Send,
) -> Result<(T, UblkDataQueueIoLoopReport), AppError> {
    let read_only = image.is_read_only();
    if let Some(initial) = initial_probe_blocks {
        if initial == 0 || initial > BlockVolumeStorageBackend::geometry(&image).block_count {
            return Err(AppError::new(
                "probe prefix is empty or exceeds its prepared backing",
            ));
        }
    }
    struct StopOnDrop(Arc<AtomicBool>);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    std::thread::scope(|scope| {
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut inspect = Some(inspect);
        let mut observer = None;
        let mut notify = |receipt: FixedDeviceReceipt| {
            let inspect = inspect
                .take()
                .ok_or_else(|| io::Error::other("repeated disk notification"))?;
            let stop = StopOnDrop(Arc::clone(&shutdown));
            observer = Some(std::thread::Builder::new().spawn_scoped(scope, move || {
                let _stop = stop;
                inspect(&receipt.open(!read_only)?, &receipt)
            })?);
            Ok(())
        };
        let result = run_ublk_data_queue_io_loop_impl(
            &mut image,
            UblkDataQueueIoLoopConfig {
                allocation_attempted: None,
                ready: Some(&mut notify),
                serving: None,
                export_requests: None,
                stop_requested: None,
                close_waker: None,
                shutdown_needs_safe_stop: false,
                publish_disk: None,
                require_no_openers: false,
                owned_fresh_slot: false,
                initial_probe_blocks,
                reconnect_device: None,
                max_iterations: None,
                shutdown: Some(Arc::clone(&shutdown)),
                io_uring_enabled: false,
                nr_hw_queues: 1,
                queue_depth: 16,
                drain_deadline_secs: 5,
            },
        );
        let observation = observer.map(|handle| handle.join());
        let service = result?;
        service.clean_close_result(read_only).map_err(AppError::new)?;
        let disk = observation
            .ok_or_else(|| AppError::new("probe disk never started"))?
            .map_err(|_| AppError::new("probe observer panicked"))?
            .map_err(|e| AppError::new(format!("observe live block device: {e}")))?;
        Ok((disk, service))
    })
}

pub fn run_ublk_data_queue_io_loop_boundary(
    reconnect_device: Option<&UblkDiskIncarnation>,
    max_iterations: u32,
    backend: &mut dyn BlockVolumeStorageBackend,
    io_uring_enabled: bool,
    nr_hw_queues: u16,
    queue_depth: u16,
    drain_deadline_secs: u64,
) -> Result<UblkDataQueueIoLoopReport, AppError> {
    run_ublk_data_queue_io_loop_impl(
        backend,
        UblkDataQueueIoLoopConfig {
            allocation_attempted: None,
            ready: None,
            serving: None,
            export_requests: None,
            stop_requested: None,
            close_waker: None,
            shutdown_needs_safe_stop: false,
            publish_disk: None,
            require_no_openers: false,
            owned_fresh_slot: false,
            initial_probe_blocks: None,
            reconnect_device,
            max_iterations: Some(max_iterations),
            shutdown: None,
            io_uring_enabled,
            nr_hw_queues,
            queue_depth,
            drain_deadline_secs,
        },
    )
}

fn run_ublk_data_queue_io_loop_impl(
    backend: &mut dyn BlockVolumeStorageBackend,
    config: UblkDataQueueIoLoopConfig<'_, '_>,
) -> Result<UblkDataQueueIoLoopReport, AppError> {
    let UblkDataQueueIoLoopConfig {
        allocation_attempted,
        mut ready,
        mut serving,
        export_requests,
        stop_requested,
        close_waker,
        shutdown_needs_safe_stop,
        mut publish_disk,
        require_no_openers,
        owned_fresh_slot,
        initial_probe_blocks,
        reconnect_device,
        max_iterations,
        shutdown,
        io_uring_enabled,
        nr_hw_queues,
        queue_depth,
        drain_deadline_secs,
    } = config;

    super::validate_ublk_drain_deadline(drain_deadline_secs)?;
    let require_safe_stop = shutdown_needs_safe_stop || require_no_openers;
    // Named standalone and delegated carriers cannot wait for a pipe reader,
    // including before their first I/O and during the final drain.
    let best_effort_output = require_no_openers || publish_disk.is_some() || reconnect_device.is_some();
    let progress: fn(std::fmt::Arguments<'_>) = if best_effort_output {
        tidefs_diagnostic_output::message
    } else {
        |line| eprintln!("{line}")
    };
    let mut inputs = UblkControlOpenInputs::read_host()?;
    let mut add_dev_input =
        UblkControlAddDevInput::from_nr_hw_queues_and_depth(nr_hw_queues, queue_depth);
    // A managed delegated attachment also observes START, but must use the
    // delegated drain path. Only the diagnostic probe uses probe shutdown.
    let probing = ready.is_some() && !require_no_openers;
    let fixed = if probing {
        Some(4096)
    } else {
        backend.fresh_only_max_io()
    };
    if let Some(max) = fixed {
        if reconnect_device.is_some()
            || nr_hw_queues != 1
            || max < 4096
            || max % 4096 != 0
            || max > add_dev_input.max_io_buf_bytes
        {
            return Err(AppError::new(
                "invalid fixed-device queue or recovery request",
            ));
        }
        add_dev_input.max_io_buf_bytes = max;
        add_dev_input.flags =
            tidefs_block_volume_adapter_ublk_control_runtime::TIDEFS_UBLK_FIXED_FEATURES;
    }
    if owned_fresh_slot {
        // Reuse the nonrecovery flag set, not the fixed device's I/O geometry.
        add_dev_input.flags =
            tidefs_block_volume_adapter_ublk_control_runtime::TIDEFS_UBLK_FIXED_FEATURES;
    }
    let mut completion_trace =
        UblkCompletionTrace::from_env(add_dev_input.nr_hw_queues, add_dev_input.queue_depth);
    #[allow(unused_assignments)]
    let mut start_dev_readiness = UblkControlStartDevReadiness::from_queue_geometry(
        add_dev_input.nr_hw_queues,
        add_dev_input.queue_depth,
        0,
    );
    let mut start_dev_uring_cmd_completed = false;
    let mut ublk_device_pair_created = false;
    let mut ublk_device_pair_deleted = false;
    let mut io_loop_attempted = false;
    let mut io_loop_completed_iterations = 0u64;
    let mut io_loop_cqes_processed = 0u64;
    let mut io_loop_commit_and_fetch_submitted = 0u64;
    let mut io_loop_failure_class = UblkDataQueueIoLoopFailureClass::HostNotAdmitted;
    let mut io_loop_errno = None;
    let mut writer_authority_loss = None;
    let mut receipt_error = None;
    let mut unpublished_removed = None;
    let mut shutdown_graceful = false;
    let mut drain_cqes_processed: u64 = 0;
    let mut drain_iterations: u64 = 0;
    let mut drain_timed_out = false;
    let mut drain_hung_io_count: u64 = 0;
    let mut final_flush = None;
    let mut stop_dev_uring_cmd_completed = false;
    let mut image_bytes_read: u64 = 0;
    let mut image_bytes_written: u64 = 0;
    let mut image_read_ops_completed: u64 = 0;
    let mut image_write_ops_completed: u64 = 0;
    let mut image_flush_ops: u64 = 0;
    let mut image_discard_ops: u64 = 0;
    let mut image_write_zeroes_ops: u64 = 0;
    let mut barrier_audit_flush_count: u64 = 0;
    let mut barrier_audit_fua_write_count: u64 = 0;
    let mut barrier_audit_failed_count: u64 = 0;
    let mut barrier_audit_total_entries: u64 = 0;
    let mut io_uring_queue_processed = false;
    let mut set_params_errno: Option<i32> = None;
    let mut data_queue_open_errno: Option<i32> = None;
    let mut data_queue_open_error_str: Option<String> = None;
    let mut feature_probe_attempted = false;
    let mut feature_probe_completed = false;
    let mut feature_mask = None;
    let mut required_features_available = false;
    let mut fresh_allocation_refused = false;
    let mut add_dev_error = None;
    let mut add_dev_attempted = false;
    let mut add_dev_completed = false;
    let mut add_dev_dev_id = None;
    let mut set_params_attempted = false;
    let mut set_params_completed = false;
    let mut set_params_block_size_bytes = None;
    let mut set_params_block_count = None;
    let mut set_params_dev_sectors = None;
    let mut data_queue_open_attempted = false;
    let mut data_queue_opened = false;
    let mut data_queue_path_for_artifact = None;
    let mut data_queue_runtime_live_at_start = false;
    let mut fetch_req_submission_attempted = false;
    let mut fetch_req_submission_completed = false;
    let mut fetch_req_required_commands = 0;
    let mut fetch_req_submitted_commands = 0;
    let mut fetch_req_first_qid = None;
    let mut fetch_req_first_tag = None;
    let mut fetch_req_last_qid = None;
    let mut fetch_req_last_tag = None;
    let mut start_dev_uring_cmd_attempted = false;
    let mut start_dev_refusal_class = Some("host_not_admitted".to_string());
    let mut start_dev_errno = None;
    let mut stop_dev_attempted = false;
    let mut del_dev_attempted = false;
    let mut del_dev_errno = None;

    // ── Device ID tracking: supports reconnect to existing devices ──
    let mut from_reconnect = false;
    let mut reconnect_dev_info = None;

    // A named reconnect is an exact recovery request. Any refusal must fail
    // closed; silently replacing the requested device with ADD_DEV would sever
    // the Pool/volume-to-kernel-device ownership proof.
    let mut recovery_pin = None;
    if let Some(expected) = reconnect_device {
        let reconnect_id = expected.dev_id;
        if !inputs.should_attempt_control_open() {
            return Err(AppError::new(format!(
                "recover ublk device {reconnect_id}: host control device is not admitted"
            )));
        }
        let ctrl_dev = open_control_device_file(&inputs.control_path).map_err(|error| {
            AppError::new(format!(
                "recover ublk device {reconnect_id}: open control device failed: {}",
                error.as_str()
            ))
        })?;
        inputs.control_open_result = Some(Ok(()));
        if require_safe_stop {
            let features = issue_get_features(ctrl_dev.as_fd()).map_err(|error| {
                AppError::new(format!("recover ublk device {reconnect_id}: GET_FEATURES failed: {}", error.as_str()))
            })?;
            super::preflight::require_safe_stop(features.features)?;
        }
        recovery_pin = Some(expected.pin().map_err(|e| {
            AppError::new(format!(
                "recover ublk device {reconnect_id}: recorded disk incarnation: {e}"
            ))
        })?);
        let dev_info = tidefs_block_volume_adapter_ublk_control_runtime::issue_get_dev_info2(
            ctrl_dev.as_fd(),
            reconnect_id,
        )
        .map_err(|error| {
            AppError::new(format!(
                "recover ublk device {reconnect_id}: GET_DEV_INFO2 failed: {}",
                error.as_str()
            ))
        })?;
        if dev_info.state
            != tidefs_block_volume_adapter_ublk_control_runtime::TIDEFS_UBLK_RECOVERY_QUIESCED_STATE
        {
            return Err(AppError::new(format!(
                "recover ublk device {reconnect_id}: kernel state {} is not quiesced",
                dev_info.state
            )));
        }
        if dev_info.dev_id != reconnect_id {
            return Err(AppError::new(format!(
                "recover ublk device {reconnect_id}: GET_DEV_INFO2 returned a different device"
            )));
        }
        let capacity =
            block_sysfs::read_attribute::<u64>(&block_sysfs::directory(reconnect_id), "size")
                .ok()
                .and_then(|sectors| sectors.checked_mul(512));
        let expected_capacity = backend
            .geometry()
            .capacity_bytes()
            .and_then(|n| u64::try_from(n).ok());
        if capacity.is_none() || capacity != expected_capacity {
            return Err(AppError::new(format!(
                "recover ublk device {reconnect_id}: capacity does not match canonical Pool volume"
            )));
        }
        let disk_ro = block_sysfs::read_attribute::<u8>(&block_sysfs::directory(reconnect_id), "ro");
        if !disk_ro.is_ok_and(|ro| ro == u8::from(backend.is_read_only())) {
            return Err(AppError::new(format!(
                "recover ublk device {reconnect_id}: read-only mode does not match canonical Pool volume"
            )));
        }
        if !UblkFeatureFlags(dev_info.flags).contains(TIDEFS_UBLK_ADD_DEV_REQUIRED_FEATURES) {
            return Err(AppError::new(format!(
                "recover ublk device {reconnect_id}: missing recovery flags"
            )));
        }
        let recovered_add_dev_input = UblkControlAddDevInput {
            nr_hw_queues: dev_info.nr_hw_queues,
            queue_depth: dev_info.queue_depth,
            max_io_buf_bytes: dev_info.max_io_buf_bytes,
            flags: UblkFeatureFlags(dev_info.flags),
        };
        tidefs_block_volume_adapter_ublk_control_runtime::build_add_dev_spec(
            recovered_add_dev_input,
        )
        .map_err(|error| {
            AppError::new(format!(
                "recover ublk device {reconnect_id}: invalid existing queue geometry or recovery flags: {}",
                error.as_str()
            ))
        })?;
        // Linux reports ublksrv_pid by looking up the stored numeric PID.
        // A new task can reuse that PID without owning this queue. The kernel's
        // recovery command, not the diagnostic PID, checks queue-file custody.
        let start_input = UblkControlStartUserRecoveryInput::from_kernel_dev_id(reconnect_id);
        let outcome =
            issue_start_user_recovery(ctrl_dev.as_fd(), start_input).map_err(|error| {
                AppError::new(format!(
                    "recover ublk device {reconnect_id}: START_USER_RECOVERY refused: {}",
                    error.as_str()
                ))
            })?;
        progress(format_args!(
            "tidefs ublk carrier: START_USER_RECOVERY succeeded for dev_id={}",
            outcome.dev_id
        ));
        add_dev_input = recovered_add_dev_input;
        completion_trace =
            UblkCompletionTrace::from_env(add_dev_input.nr_hw_queues, add_dev_input.queue_depth);
        reconnect_dev_info = Some(dev_info);
        from_reconnect = true;
    }

    if inputs.should_attempt_control_open() {
        match open_control_device_file(&inputs.control_path) {
            Ok(control_device) => {
                inputs.control_open_result = Some(Ok(()));
                feature_probe_attempted = true;
                let current_probe_result = issue_get_features(control_device.as_fd());
                match &current_probe_result {
                    Ok(outcome) => {
                        feature_probe_completed = true;
                        if require_safe_stop {
                            super::preflight::require_safe_stop(outcome.features)?;
                        }
                        feature_mask = Some(outcome.features.bits());
                        required_features_available =
                            outcome.features.contains(add_dev_input.flags);
                    }
                    Err(error) => {
                        io_loop_failure_class = UblkDataQueueIoLoopFailureClass::FeatureProbeFailed;
                        start_dev_refusal_class = Some(error.as_str().to_string());
                    }
                }
                if current_probe_result
                    .as_ref()
                    .is_ok_and(|outcome| outcome.features.contains(add_dev_input.flags))
                {
                    add_dev_attempted = should_issue_fresh_device_setup(from_reconnect);
                    // Cross the boundary before issuing any allocation work.
                    // A missing success report cannot exclude a live device.
                    if let Some(attempted) = allocation_attempted {
                        *attempted = true;
                    }
                    // This guard outlives startup, the queue, and device cleanup.
                    let mut fresh_slot_guard = None;
                    let current_add_dev_result = if from_reconnect {
                        // START_USER_RECOVERY retained this exact device and its
                        // existing queue geometry; never create a replacement.
                        Ok(tidefs_block_volume_adapter_ublk_control_runtime::UblkControlAddDevOutcome::from_dev_info(
                            reconnect_dev_info.expect("named recovery retained GET_DEV_INFO2")
                        ))
                    } else {
                        use tidefs_block_volume_adapter_ublk_control_runtime::control_slot_guard::{
                            allocate_delegated, allocate_fresh_owned, allocate_local, FreshSlotAllocationError,
                        };
                        // The allocation lock ends before the device starts serving.
                        let allocation = open_control_device_file(&inputs.control_path);
                        if owned_fresh_slot || publish_disk.is_some() {
                            allocation.map_err(|error| {
                                fresh_allocation_refused = true;
                                format!("open ublk allocation: {}", error.as_str())
                            }).and_then(|allocation| {
                                let result = if let Some(publication) = &publish_disk {
                                    publication.slot.allocate(allocation, add_dev_input)
                                } else {
                                    allocate_fresh_owned(allocation, add_dev_input).map(|(disk, guard)| {
                                        fresh_slot_guard = Some(guard);
                                        disk
                                    })
                                };
                                result.map_err(|error| {
                                    let cause = match error {
                                        FreshSlotAllocationError::Refused(cause) => {
                                            fresh_allocation_refused = true;
                                            cause
                                        }
                                        FreshSlotAllocationError::Uncertain(cause) => cause,
                                    };
                                    format!("allocate ublk slot: {cause}")
                                })
                            })
                        } else {
                            let allocation = allocation.map_err(|e| AppError::new(format!(
                                "open ublk allocation: {}", e.as_str()
                            )))?;
                            let result = if require_no_openers {
                                allocate_delegated(allocation, add_dev_input)
                            } else {
                                allocate_local(allocation, add_dev_input)
                            };
                            result.map_err(|e| format!("allocate ublk slot: {e}"))
                        }
                    };
                    if let Ok(add_outcome) = &current_add_dev_result {
                        add_dev_completed = true;
                        add_dev_dev_id = Some(add_outcome.dev_info.dev_id);
                        ublk_device_pair_created = true;
                        // Only the resize probe advertises a prefix of a prepared image.
                        // Workers retain the full backing geometry when Linux grows the disk.
                        let mut geometry = backend.geometry();
                        if let Some(initial) = initial_probe_blocks {
                            geometry.block_count = initial;
                        }
                        let requested = (add_dev_input.nr_hw_queues, add_dev_input.queue_depth);
                        let granted = (
                            add_outcome.dev_info.nr_hw_queues,
                            add_outcome.dev_info.queue_depth,
                        );
                        if !crate::queue_shape::exact(requested, granted) {
                            io_loop_failure_class =
                                UblkDataQueueIoLoopFailureClass::QueueShapeMismatch {
                                    requested,
                                    granted,
                                };
                            start_dev_refusal_class =
                                Some(io_loop_failure_class.as_str().to_string());
                        } else if let Ok(mut parameter_report) =
                            build_ublk_parameter_spec_report_with_geometry(
                                geometry,
                                add_dev_input.nr_hw_queues,
                                add_dev_input.queue_depth,
                                backend.is_read_only(),
                            )
                        {
                            if backend.writes_through() {
                                parameter_report.params.basic.attrs &= !tidefs_ublk_abi::UBLK_ATTR_VOLATILE_CACHE;
                            }
                            // Keep request geometry distinct from recovery mode. An ordinary
                            // Pool accepts a whole edit under one capacity check; splitting
                            // at discard or page boundaries can expose a refused write prefix.
                            let transfer = fixed.or_else(|| {
                                (!from_reconnect && backend.accepts_whole_pool_requests())
                                    .then_some(add_dev_input.max_io_buf_bytes)
                            });
                            if let Some(bytes) = transfer {
                                parameter_report.params.basic.max_sectors = bytes / 512;
                                parameter_report.params.basic.chunk_sectors = 0;
                                let discard = &mut parameter_report.params.discard;
                                discard.max_discard_sectors =
                                    discard.max_discard_sectors.min(bytes / 512);
                                // The transfer limit can cap, but not enable, zeroing.
                                discard.max_write_zeroes_sectors =
                                    discard.max_write_zeroes_sectors.min(bytes / 512);
                                parameter_report.params.seg.max_segment_size = bytes;
                                // Linux splits at the segment count independently of the
                                // byte limit. Admit a segment per 4 KiB without enlarging
                                // the buffer (at most the 1 MiB default checked above).
                                parameter_report.params.seg.max_segments =
                                    (bytes / tidefs_ublk_abi::UBLK_MIN_SEGMENT_SIZE) as u16;
                            }
                            set_params_block_size_bytes =
                                u64::try_from(geometry.block_size_bytes).ok();
                            set_params_block_count = u64::try_from(geometry.block_count).ok();
                            set_params_dev_sectors =
                                Some(parameter_report.params.basic.dev_sectors);
                            let set_params_result =
                                if !should_issue_fresh_device_setup(from_reconnect) {
                                    // The retained device is already started. Linux
                                    // rejects SET_PARAMS during user recovery; its
                                    // canonical parameters and capacity were
                                    // validated before START_USER_RECOVERY.
                                    Ok(())
                                } else {
                                    let set_params_input =
                                        UblkControlSetParamsInput::from_kernel_dev_id_and_params(
                                            add_outcome.dev_info.dev_id,
                                            parameter_report.params,
                                        );
                                    set_params_attempted = true;
                                    issue_set_params(control_device.as_fd(), set_params_input)
                                        .map(|_| ())
                                };
                            if set_params_result.is_ok() {
                                set_params_completed = !from_reconnect;
                                // Open data queue runtime
                                let data_queue_input =
                                    UblkDataQueueRuntimeOpenInput::from_kernel_dev_id(
                                        add_outcome.dev_info.dev_id,
                                        0,
                                        add_dev_input.nr_hw_queues,
                                        add_dev_input.queue_depth,
                                    );
                                let data_queue_path =
                                    ublk_data_queue_device_path(data_queue_input.dev_id);
                                data_queue_open_attempted = true;
                                data_queue_path_for_artifact = Some(data_queue_path.clone());
                                let data_queue_open_result =
                                    open_data_queue_runtime(&data_queue_path, data_queue_input);
                                if let Ok(mut data_queue_runtime) = data_queue_open_result {
                                    data_queue_opened = true;
                                    // Submit FETCH_REQs
                                    fetch_req_submission_attempted = true;
                                    fetch_req_required_commands =
                                        u32::from(add_dev_input.nr_hw_queues)
                                            * u32::from(add_dev_input.queue_depth);
                                    let fetch_submission_result =
                                        submit_runtime_all_queues_fetch_reqs_without_wait(
                                            &mut data_queue_runtime,
                                        );
                                    if let Ok(fetch_outcome) = &fetch_submission_result {
                                        fetch_req_submission_completed = true;
                                        fetch_req_required_commands =
                                            fetch_outcome.all_queues_required_fetch_commands;
                                        fetch_req_submitted_commands =
                                            fetch_outcome.submitted_fetch_commands;
                                        data_queue_runtime_live_at_start =
                                            fetch_outcome.data_queue_runtime_live;
                                        if fetch_outcome.submitted_fetch_commands
                                            >= fetch_outcome.all_queues_required_fetch_commands
                                            && fetch_outcome.all_queues_required_fetch_commands > 0
                                        {
                                            fetch_req_first_qid = Some(0);
                                            fetch_req_last_qid =
                                                Some(add_dev_input.nr_hw_queues - 1);
                                            fetch_req_first_tag = fetch_outcome.first_submitted_tag;
                                            fetch_req_last_tag = fetch_outcome.last_submitted_tag;
                                        }
                                        for qid in 0..add_dev_input.nr_hw_queues {
                                            for tag in 0..add_dev_input.queue_depth {
                                                completion_trace.record_fetch_submitted(qid, tag);
                                            }
                                        }
                                        start_dev_readiness = fetch_outcome.start_dev_readiness();
                                        if start_dev_readiness.all_fetches_ready() {
                                            // Submit START_DEV
                                            let daemon_pid = i32::try_from(std::process::id())
                                                .unwrap_or(i32::MAX);
                                            let start_dev_input =
                                                UblkControlStartDevInput::from_kernel_dev_id_and_daemon_pid(
                                                    add_outcome.dev_info.dev_id,
                                                    daemon_pid,
                                                );
                                            start_dev_uring_cmd_attempted = true;
                                            let sd_result = if from_reconnect {
                                                let end_input = tidefs_block_volume_adapter_ublk_control_runtime::UblkControlEndUserRecoveryInput::from_kernel_dev_id_and_daemon_pid(
                                                    add_outcome.dev_info.dev_id,
                                                    daemon_pid,
                                                );
                                                match tidefs_block_volume_adapter_ublk_control_runtime::issue_end_user_recovery(control_device.as_fd(), end_input) {
                                                    Ok(outcome) => {
                                                        progress(format_args!("ublk-serve: reconnect END_USER_RECOVERY ok dev={}", outcome.dev_id));
                                                        Ok(tidefs_block_volume_adapter_ublk_control_runtime::UblkControlStartDevOutcome::from_input(start_dev_input))
                                                    }
                                                    Err(e) => {
                                                        progress(format_args!("ublk-serve: END_USER_RECOVERY failed: {}", e.as_str()));
                                                        Err(tidefs_block_volume_adapter_ublk_control_runtime::UblkControlStartDevError::UblkCommandErrno(e.errno().unwrap_or(-libc::EIO)))
                                                    }
                                                }
                                            } else {
                                                issue_start_dev(
                                                    control_device.as_fd(),
                                                    start_dev_input,
                                                    start_dev_readiness,
                                                )
                                            };
                                            if sd_result.is_ok() {
                                                start_dev_uring_cmd_completed = true;
                                                drop(recovery_pin.take());
                                                if let Some(publication) = publish_disk.take() {
                                                    if let Err(e) =
                                                        UblkDiskIncarnation::from_started(
                                                            add_outcome.dev_info.dev_id,
                                                        )
                                                        .and_then(publication.publish)
                                                    {
                                                        receipt_error = Some(io::Error::other(format!("publish standalone ublk disk incarnation: {e}")));
                                                        unpublished_removed =
                                                            Some(publication.unpublished_removed);
                                                    }
                                                }
                                                if shutdown.is_some()
                                                    && ready.is_none()
                                                    && receipt_error.is_none()
                                                {
                                                    if let Some(notify) = serving.take() {
                                                        notify(add_outcome.dev_info.dev_id);
                                                    }
                                                    progress(format_args!(
                                                        "tidefs ublk carrier: serving /dev/ublkb{}",
                                                        add_outcome.dev_info.dev_id
                                                    ));
                                                }
                                                start_dev_refusal_class = None;
                                                io_loop_failure_class =
                                                    UblkDataQueueIoLoopFailureClass::None;
                                                // Live I/O loop: process CQEs and
                                                // submit COMMIT_AND_FETCH for each
                                                // incoming I/O request.
                                                io_loop_attempted = true;
                                                // Force io_uring task-work processing on the
                                                // data-queue ring before the I/O loop blocks in
                                                // submit_and_wait.  The partition-scan work
                                                // scheduled during START_DEV may already have
                                                // submitted I/O whose CQEs can be reaped now.
                                                // Any task-work callback (ublk_cmd_tw_cb) that
                                                // the kernel deferred will run inside submit().
                                                let _ = data_queue_runtime.ring_mut().submit();
                                                let mut data_workers: Vec<DataQueueWorker> = (0
                                                    ..add_dev_input.nr_hw_queues)
                                                    .map(|queue_id| {
                                                        let mut worker = DataQueueWorker::new(
                                                            queue_id,
                                                            backend.geometry(),
                                                        );
                                                        if best_effort_output {
                                                            worker.barrier_audit.use_best_effort_output();
                                                        }
                                                        worker
                                                    })
                                                    .collect();
                                                // Writes and ring-backed reads complete scratch access before returning.
                                                let mut scratch = Vec::new();
                                                let mut io_uring_dispatcher: Option<
                                                    UblkIoUringDispatcher,
                                                > = if io_uring_enabled {
                                                    backend.direct_backing_fd().and_then(|fd| {
                                                        UblkIoUringDispatcher::new(fd).ok()
                                                    })
                                                } else {
                                                    None
                                                };
                                                if let Some(notify) = ready.take() {
                                                    if let Err(e) =
                                                        FixedDeviceReceipt::from_started(
                                                            control_device.as_fd(),
                                                            add_outcome.dev_info.dev_id,
                                                        )
                                                        .and_then(notify)
                                                    {
                                                        receipt_error = Some(e);
                                                        if let Some(flag) = &shutdown {
                                                            flag.store(true, Ordering::Relaxed);
                                                        }
                                                    }
                                                }
                                                let mut remaining = max_iterations;
                                                let supports_safe_stop = feature_mask.is_some_and(|mask| {
                                                    mask & UblkFeatureFlags::SAFE_STOP_DEV.bits() != 0
                                                });
                                                let mut close_poll = close_waker.map(QueueWakePoll::new);
                                                let mut standalone_stop: Option<StandaloneStop> = None;
                                                let mut stop_retry_at = None;
                                                'io_loop: while unpublished_removed.is_none() {
                                                    if let Err(error) =
                                                        backend.maintain_writer_authority()
                                                    {
                                                        progress(format_args!(
                                                            "tidefs ublk-serve: clustered writer authority lost; fencing I/O and tearing down device: {error}"
                                                        ));
                                                        io_loop_failure_class =
                                                            UblkDataQueueIoLoopFailureClass::IoLoopPrematureExit;
                                                        writer_authority_loss =
                                                            Some(error.to_string());
                                                        break 'io_loop;
                                                    }
                                                    if standalone_stop.as_ref().is_some_and(StandaloneStop::is_ready) {
                                                        let (request, result) = standalone_stop.take().expect("finished stop").complete();
                                                        match result {
                                                            Err(error) => {
                                                                if let Some(request) = request {
                                                                    let _ = request.send(Err(error));
                                                                } else {
                                                                    let busy = error.raw_os_error() == Some(libc::EBUSY);
                                                                    let errno = error.raw_os_error();
                                                                    if !stop_retry_at.is_some_and(|(_, last_errno)| last_errno == errno) {
                                                                        if busy {
                                                                            progress(format_args!("tidefs ublk-serve: waiting for Linux block openers before requested shutdown (device {})", add_outcome.dev_info.dev_id));
                                                                        } else {
                                                                            progress(format_args!("tidefs ublk-serve: requested shutdown refused; keeping the disk live: {error}"));
                                                                        }
                                                                    }
                                                                    // No caller is waiting to retry an asynchronous stop.
                                                                    // Keep the request pending without withdrawing the disk.
                                                                    stop_retry_at = Some((Instant::now() + ASYNC_STOP_RETRY, errno));
                                                                }
                                                            }
                                                            Ok(()) => {
                                                                stop_dev_attempted = true;
                                                                stop_dev_uring_cmd_completed = true;
                                                                shutdown_graceful = true;
                                                                if let Some(flag) = &shutdown {
                                                                    flag.store(true, Ordering::Release);
                                                                }
                                                                if let Some(request) = request {
                                                                    let _ = request.send(Ok(()));
                                                                }
                                                                break 'io_loop;
                                                            }
                                                        }
                                                    }
                                                    if standalone_stop.is_none() {
                                                        // Only carriers outside ordinary local named attachment
                                                        // can reach the manual fallback without safe-stop support.
                                                        let shutdown_pending = shutdown.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire));
                                                        if let Some(flag) = &shutdown {
                                                            let manual_stop = !require_safe_stop && !supports_safe_stop && stop_requested.as_ref()
                                                                .is_some_and(|signal| signal.load(Ordering::Acquire));
                                                            if (shutdown_pending && !shutdown_needs_safe_stop) || manual_stop {
                                                                flag.store(true, Ordering::Release);
                                                                progress(format_args!("tidefs ublk-serve: shutdown signal received, draining I/O loop"));
                                                                io_loop_failure_class = UblkDataQueueIoLoopFailureClass::None;
                                                                shutdown_graceful = true;
                                                                break 'io_loop;
                                                            }
                                                        }
                                                        let request = export_requests.as_ref().and_then(|inbox| inbox.try_recv().ok());
                                                        let async_stop = request.is_none() && supports_safe_stop && match stop_retry_at {
                                                            Some((retry, _)) => Instant::now() >= retry,
                                                            None => (shutdown_needs_safe_stop && shutdown_pending)
                                                                || stop_requested.as_ref().is_some_and(|signal| {
                                                                    // Only the serving queue consumes an asynchronous stop request.
                                                                    signal.load(Ordering::Acquire) && signal.swap(false, Ordering::AcqRel)
                                                                }),
                                                        };
                                                        if let Some(request) = request.as_ref().filter(|_| !supports_safe_stop) {
                                                            let _ = request.send(Err(io::Error::new(io::ErrorKind::Unsupported,
                                                                "kernel does not support ublk TRY_STOP_DEV; ordinary export cannot safely exclude block openers")));
                                                        } else if request.is_some() || async_stop {
                                                            // Linux may wait on partition I/O. Keep serving the
                                                            // queue while normal stop is still undecided.
                                                            match StandaloneStop::start(&control_device, add_outcome.dev_info.dev_id, request.as_ref(), close_waker) {
                                                                Ok(stop) => standalone_stop = Some(stop),
                                                                Err(error) => {
                                                                    if let Some(request) = request {
                                                                        let _ = request.send(Err(error));
                                                                    } else {
                                                                        if !stop_retry_at.is_some_and(|(_, last_errno)| last_errno == error.raw_os_error()) {
                                                                            progress(format_args!("tidefs ublk-serve: could not start requested shutdown; keeping the disk live: {error}"));
                                                                        }
                                                                        stop_retry_at = Some((Instant::now() + ASYNC_STOP_RETRY, error.raw_os_error()));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                    if export_requests.is_some() && standalone_stop.is_none()
                                                        && stop_retry_at.is_none()
                                                        && !shutdown.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
                                                        && !stop_requested.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
                                                    {
                                                        backend.serve_named_pack_request(add_outcome.dev_info.dev_id);
                                                    }
                                                    if !poll_budget::take(&mut remaining) {
                                                        break 'io_loop;
                                                    }
                                                    if let Some(poll) = &mut close_poll {
                                                        poll.arm(&mut data_queue_runtime);
                                                    }
                                                    match poll_data_queue(&mut data_queue_runtime) {
                                                        Ok(true) => {
                                                            io_loop_completed_iterations =
                                                                io_loop_completed_iterations
                                                                    .saturating_add(1);
                                                        }
                                                        Ok(false) => {}
                                                        Err(e) => {
                                                            io_loop_failure_class =
                                                                UblkDataQueueIoLoopFailureClass::IoLoopErrno;
                                                            io_loop_errno = e.raw_os_error();
                                                            break 'io_loop;
                                                        }
                                                    }
                                                    let mut close_notified = false;
                                                    let mut pending_fetch_tags: Vec<(
                                                        u16,
                                                        u16,
                                                        bool,
                                                    )> = Vec::new();
                                                    {
                                                        while let Some(cqe) =
                                                            pop_data_cqe(&mut data_queue_runtime)
                                                        {
                                                            io_loop_cqes_processed += 1;
                                                            let user_data = cqe.user_data();
                                                            if close_poll.as_mut().is_some_and(|poll| poll.handle(user_data, cqe.result())) {
                                                                close_notified = true;
                                                                continue;
                                                            }
                                                            if is_fetch_req_user_data(user_data) {
                                                                let (q_id, tag) =
                                                                    decode_fetch_req_user_data(
                                                                        user_data,
                                                                    );
                                                                if cqe.result() < 0 {
                                                                    completion_trace
                                                                        .record_fetch_cqe_error(
                                                                            q_id,
                                                                            tag,
                                                                            false,
                                                                            cqe.result(),
                                                                        );
                                                                    continue;
                                                                }
                                                                pending_fetch_tags
                                                                    .push((q_id, tag, false));
                                                            } else if is_commit_and_fetch_user_data(
                                                                user_data,
                                                            ) {
                                                                let (q_id, tag) =
                                                                    decode_commit_and_fetch_user_data(
                                                                        user_data,
                                                                    );
                                                                if cqe.result() < 0 {
                                                                    completion_trace
                                                                        .record_fetch_cqe_error(
                                                                            q_id,
                                                                            tag,
                                                                            true,
                                                                            cqe.result(),
                                                                        );
                                                                    continue;
                                                                }
                                                                completion_trace
                                                                    .record_completion_cqe(
                                                                        q_id, tag,
                                                                    );
                                                                pending_fetch_tags
                                                                    .push((q_id, tag, true));
                                                            }
                                                        }
                                                    }
                                                    if !close_notified && standalone_stop.is_none()
                                                        && !shutdown.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
                                                        && !stop_requested.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
                                                    {
                                                        backend.service_writeback(pending_fetch_tags.is_empty());
                                                    }
                                                    for (q_id, tag, is_reissued_fetch) in
                                                        pending_fetch_tags
                                                    {
                                                        let mut result: i32;
                                                        if let Some(worker) =
                                                            data_workers.get_mut(usize::from(q_id))
                                                        {
                                                            if let Some(io_desc) =
                                                                data_queue_runtime
                                                                    .io_desc_for_queue(q_id, tag)
                                                                    .copied()
                                                            {
                                                                completion_trace
                                                                    .record_request_fetched(
                                                                        q_id,
                                                                        tag,
                                                                        UblkCompletionOperationKind::from_ublk_op(io_desc.op()),
                                                                        is_reissued_fetch,
                                                                    );
                                                                let before_bytes_read =
                                                                    worker.bytes_read;
                                                                let before_bytes_written =
                                                                    worker.bytes_written;
                                                                let before_read_ops =
                                                                    worker.read_ops;
                                                                let before_write_ops =
                                                                    worker.write_ops;
                                                                let before_flush_ops =
                                                                    worker.flush_ops;
                                                                let before_discard_ops =
                                                                    worker.discard_ops;
                                                                let before_write_zeroes_ops =
                                                                    worker.write_zeroes_ops;

                                                                io_uring_queue_processed |= io_uring_dispatcher.is_some();
                                                                let worker_result = dispatch_queued_request(
                                                                    &data_queue_runtime,
                                                                    worker,
                                                                    backend,
                                                                    io_uring_dispatcher.as_mut(),
                                                                    (q_id, tag, &io_desc),
                                                                    add_dev_input.max_io_buf_bytes,
                                                                    &mut scratch,
                                                                );

                                                                result = match worker_result {
                                                                    Ok(entry) => {
                                                                        entry.io_cmd.result
                                                                    }
                                                                    Err(error) => {
                                                                        error.linux_errno()
                                                                    }
                                                                };
                                                                result = completion_trace
                                                                    .maybe_inject_terminal_result(
                                                                        UblkCompletionOperationKind::from_ublk_op(
                                                                            io_desc.op(),
                                                                        ),
                                                                        result,
                                                                    );

                                                                image_bytes_read += worker
                                                                    .bytes_read
                                                                    .saturating_sub(
                                                                        before_bytes_read,
                                                                    );
                                                                image_bytes_written += worker
                                                                    .bytes_written
                                                                    .saturating_sub(
                                                                        before_bytes_written,
                                                                    );
                                                                image_read_ops_completed +=
                                                                    worker.read_ops.saturating_sub(
                                                                        before_read_ops,
                                                                    );
                                                                image_write_ops_completed += worker
                                                                    .write_ops
                                                                    .saturating_sub(
                                                                        before_write_ops,
                                                                    );
                                                                image_flush_ops += worker
                                                                    .flush_ops
                                                                    .saturating_sub(
                                                                        before_flush_ops,
                                                                    );
                                                                image_discard_ops += worker
                                                                    .discard_ops
                                                                    .saturating_sub(
                                                                        before_discard_ops,
                                                                    );
                                                                image_write_zeroes_ops += worker
                                                                    .write_zeroes_ops
                                                                    .saturating_sub(
                                                                        before_write_zeroes_ops,
                                                                    );
                                                            } else {
                                                                result = -libc::EINVAL;
                                                            }
                                                        } else {
                                                            result = -libc::EINVAL;
                                                        }

                                                        let commit_input =
                                                            UblkDataQueueCommitAndFetchInput {
                                                                q_id,
                                                                tag,
                                                                nr_hw_queues: add_dev_input
                                                                    .nr_hw_queues,
                                                                queue_depth: add_dev_input
                                                                    .queue_depth,
                                                                result,
                                                                addr_or_zone_append_lba: 0,
                                                            };
                                                        let readiness =
                                                            UblkDataQueueCommitAndFetchReadiness {
                                                                data_queue_runtime_live: true,
                                                                fetched_request_available: true,
                                                                completion_result_ready: true,
                                                            };
                                                        match submit_runtime_commit_and_fetch_without_wait(
                                                            &mut data_queue_runtime,
                                                            commit_input,
                                                            readiness,
                                                        ) {
                                                            Ok(_) => {
                                                                completion_trace
                                                                    .record_completion_submitted(
                                                                        q_id, tag, result,
                                                                    );
                                                                io_loop_commit_and_fetch_submitted += 1;
                                                            }
                                                            Err(error) => {
                                                                io_loop_failure_class = UblkDataQueueIoLoopFailureClass::CompletionSubmitFailed;
                                                                io_loop_errno = error.errno();
                                                                completion_trace
                                                                    .record_completion_submit_failed(
                                                                        q_id, tag, result,
                                                                    );
                                                                break 'io_loop;
                                                            }
                                                        }
                                                    }
                                                    if !data_queue_path.exists() {
                                                        io_loop_failure_class = UblkDataQueueIoLoopFailureClass::IoLoopPrematureExit;
                                                        break 'io_loop;
                                                    }
                                                }

                                                if let Some(stop) = standalone_stop {
                                                    // Cancelling the data ring releases requests that may be
                                                    // holding the kernel's stop. Join the one stop worker
                                                    // before inspecting the dead slot; do not stop it again.
                                                    drop(data_queue_runtime);
                                                    let (request, _) = stop.complete();
                                                    if let Some(slot) = &fresh_slot_guard {
                                                        // TRY_STOP_DEV can refuse a busy opener while Linux
                                                        // is still releasing the now-closed data queue.
                                                        if let Err(error) = slot.retire_dead(&control_device, Duration::from_millis(250)) {
                                                            progress(format_args!("ublk-serve: failed to retire lost serving queue: {error}"));
                                                        }
                                                    }
                                                    // Retirement does not release Pool custody cleanly.
                                                    if let Some(request) = request {
                                                        let _ = request.send(Err(io::Error::other(
                                                            "ublk queue failed during normal export",
                                                        )));
                                                    }
                                                    return Err(AppError::new("ublk queue failed during safe stop; Pool custody retained"));
                                                }

                                                // Stop before dropping the queue. Retire outstanding tags
                                                // without starting another backend request after the last poll.
                                                if max_iterations.is_some()
                                                    || unpublished_removed.is_some()
                                                {
                                                    stop_dev_attempted = true;
                                                    match stop_and_retire_tags(
                                                        control_device.as_fd(),
                                                        add_outcome.dev_info.dev_id,
                                                        &mut data_queue_runtime,
                                                        add_dev_input.nr_hw_queues,
                                                        add_dev_input.queue_depth,
                                                        None,
                                                    ) {
                                                        Ok(()) => {
                                                            stop_dev_uring_cmd_completed = true
                                                        }
                                                        Err(e) => {
                                                            io_loop_failure_class = UblkDataQueueIoLoopFailureClass::IoLoopPrematureExit;
                                                            progress(format_args!(
                                                                "ublk stop before queue release failed: {e}"
                                                            ));
                                                        }
                                                    }
                                                }
                                                // ── Shutdown drain and final flush ──────────
                                                if (shutdown_graceful
                                                    || writer_authority_loss.is_some())
                                                    && start_dev_uring_cmd_completed
                                                {
                                                    // In the non-recovering profile a fetch SQE is waiting
                                                    // for *future* work, not an accepted backend mutation.
                                                    // Stop admission before waiting for idle tags to retire.
                                                    // This server dispatches synchronously on one queue.
                                                    let drain_budget = Duration::from_secs(drain_deadline_secs);
                                                    let mut drain_deadline = Instant::now() + drain_budget;
                                                    if require_no_openers {
                                                        stop_and_retire_tags(
                                                            control_device.as_fd(),
                                                            add_outcome.dev_info.dev_id,
                                                            &mut data_queue_runtime,
                                                            add_dev_input.nr_hw_queues,
                                                            add_dev_input.queue_depth,
                                                            Some(drain_deadline),
                                                        )
                                                        .map_err(|e| {
                                                            AppError::new(format!(
                                                                "delegated ublk close refused: {e}"
                                                            ))
                                                        })?;
                                                        stop_dev_attempted = true;
                                                        stop_dev_uring_cmd_completed = true;
                                                    } else if probing {
                                                        stop_dev_attempted = true;
                                                        match stop_and_retire_tags(
                                                            control_device.as_fd(),
                                                            add_outcome.dev_info.dev_id,
                                                            &mut data_queue_runtime,
                                                            add_dev_input.nr_hw_queues,
                                                            add_dev_input.queue_depth,
                                                            None,
                                                        ) {
                                                            Ok(()) => {
                                                                stop_dev_uring_cmd_completed = true
                                                            }
                                                            Err(e) => progress(format_args!(
                                                                "probe device stop failed: {e}"
                                                            )),
                                                        }
                                                    } else if fixed.is_some() {
                                                        stop_dev_attempted = true;
                                                        match issue_stop_dev(control_device.as_fd(),UblkControlStopDevInput::from_kernel_dev_id(add_outcome.dev_info.dev_id)){
                                                            Ok(_)=>stop_dev_uring_cmd_completed=true,
                                                            Err(e)=>progress(format_args!("fixed export STOP_DEV refused: {e:?}")),
                                                        }
                                                    }
                                                    if !require_no_openers {
                                                        drain_deadline = Instant::now() + drain_budget;
                                                    }
                                                    progress(format_args!("tidefs ublk-serve: shutdown phase: draining in-flight I/O (deadline {drain_deadline_secs}s)"));
                                                    'drain: loop {
                                                        if stop_dev_uring_cmd_completed
                                                            && data_queue_runtime
                                                                .in_flight_counter()
                                                                .load()
                                                                == 0
                                                        {
                                                            break 'drain;
                                                        }
                                                        if writer_authority_loss.is_none() {
                                                            if let Err(error) =
                                                                backend.maintain_writer_authority()
                                                            {
                                                                progress(format_args!(
                                                                    "tidefs ublk-serve: writer authority lost during shutdown drain; backend fenced: {error}"
                                                                ));
                                                                writer_authority_loss =
                                                                    Some(error.to_string());
                                                            }
                                                        }
                                                        if std::time::Instant::now()
                                                            >= drain_deadline
                                                        {
                                                            drain_timed_out = true;
                                                            progress(format_args!(
                                                                "tidefs ublk-serve: shutdown drain deadline expired"
                                                            ));
                                                            break 'drain;
                                                        }
                                                        match poll_data_queue(
                                                            &mut data_queue_runtime,
                                                        ) {
                                                            Ok(true) => {
                                                                drain_iterations += 1;
                                                            }
                                                            Ok(false) => {}
                                                            Err(error) => {
                                                                io_loop_failure_class = UblkDataQueueIoLoopFailureClass::IoLoopErrno;
                                                                io_loop_errno =
                                                                    error.raw_os_error();
                                                                progress(format_args!("ublk shutdown drain wait failed: {error}"));
                                                                break 'drain;
                                                            }
                                                        }
                                                        let mut pending_tags: Vec<(
                                                            u16,
                                                            u16,
                                                            bool,
                                                        )> = Vec::new();
                                                        {
                                                            while let Some(cqe) = pop_data_cqe(
                                                                &mut data_queue_runtime,
                                                            ) {
                                                                drain_cqes_processed += 1;
                                                                let user_data = cqe.user_data();
                                                                if is_fetch_req_user_data(user_data)
                                                                {
                                                                    let (q_id, tag) =
                                                                        decode_fetch_req_user_data(
                                                                            user_data,
                                                                        );
                                                                    if cqe.result() < 0 {
                                                                        completion_trace
                                                                            .record_fetch_cqe_error(
                                                                                q_id,
                                                                                tag,
                                                                                false,
                                                                                cqe.result(),
                                                                            );
                                                                        continue;
                                                                    }
                                                                    pending_tags
                                                                        .push((q_id, tag, false));
                                                                } else if is_commit_and_fetch_user_data(user_data)
                                                                {
                                                                    let (q_id, tag) =
                                                                        decode_commit_and_fetch_user_data(
                                                                            user_data,
                                                                        );
                                                                    if cqe.result() < 0 {
                                                                        completion_trace
                                                                            .record_fetch_cqe_error(
                                                                                q_id,
                                                                                tag,
                                                                                true,
                                                                                cqe.result(),
                                                                            );
                                                                        continue;
                                                                    }
                                                                    completion_trace
                                                                        .record_completion_cqe(
                                                                            q_id, tag,
                                                                        );
                                                                    pending_tags
                                                                        .push((q_id, tag, true));
                                                                }
                                                            }
                                                        }
                                                        if pending_tags.is_empty() {
                                                            // An ordinary queue has drained the requests it saw.
                                                            // The idle FETCH slots cannot retire until STOP_DEV.
                                                            // Handle any late fetch racing with STOP as a failed
                                                            // request, then drain cancellation CQEs before flushing.
                                                            if !stop_dev_attempted {
                                                                stop_dev_attempted = true;
                                                                match stop_and_retire_tags(
                                                                    control_device.as_fd(),
                                                                    add_outcome.dev_info.dev_id,
                                                                    &mut data_queue_runtime,
                                                                    add_dev_input.nr_hw_queues,
                                                                    add_dev_input.queue_depth,
                                                                    None,
                                                                ) {
                                                                    Ok(()) => stop_dev_uring_cmd_completed = true,
                                                                    Err(error) => progress(format_args!("ublk shutdown STOP_DEV failed: {error}")),
                                                                }
                                                            }
                                                            break 'drain;
                                                        }
                                                        for (q_id, tag, is_reissued_fetch) in
                                                            pending_tags
                                                        {
                                                            let mut result: i32;
                                                            if probing {
                                                                result = -libc::ENODEV;
                                                            } else if let Some(ref mut worker) =
                                                                data_workers
                                                                    .get_mut(usize::from(q_id))
                                                            {
                                                                if let Some(io_desc) =
                                                                    data_queue_runtime
                                                                        .io_desc_for_queue(
                                                                            q_id, tag,
                                                                        )
                                                                        .copied()
                                                                {
                                                                    completion_trace
                                                                        .record_request_fetched(
                                                                            q_id,
                                                                            tag,
                                                                            UblkCompletionOperationKind::from_ublk_op(io_desc.op()),
                                                                            is_reissued_fetch,
                                                                        );
                                                                    io_uring_queue_processed |= io_uring_dispatcher.is_some();
                                                                    let worker_result = dispatch_queued_request(
                                                                        &data_queue_runtime,
                                                                        worker,
                                                                        backend,
                                                                        io_uring_dispatcher.as_mut(),
                                                                        (q_id, tag, &io_desc),
                                                                        add_dev_input.max_io_buf_bytes,
                                                                        &mut scratch,
                                                                    );
                                                                    result = match worker_result {
                                                                        Ok(entry) => {
                                                                            entry.io_cmd.result
                                                                        }
                                                                        Err(error) => {
                                                                            error.linux_errno()
                                                                        }
                                                                    };
                                                                    result = completion_trace
                                                                        .maybe_inject_terminal_result(
                                                                            UblkCompletionOperationKind::from_ublk_op(
                                                                                io_desc.op(),
                                                                            ),
                                                                            result,
                                                                        );
                                                                } else {
                                                                    result = -libc::EINVAL;
                                                                }
                                                            } else {
                                                                result = -libc::EINVAL;
                                                            }
                                                            let commit_input =
                                                                UblkDataQueueCommitAndFetchInput {
                                                                    q_id,
                                                                    tag,
                                                                    nr_hw_queues: add_dev_input
                                                                        .nr_hw_queues,
                                                                    queue_depth: add_dev_input
                                                                        .queue_depth,
                                                                    result,
                                                                    addr_or_zone_append_lba: 0,
                                                                };
                                                            let readiness = UblkDataQueueCommitAndFetchReadiness {
                                                                data_queue_runtime_live: true,
                                                                fetched_request_available: true,
                                                                completion_result_ready: true,
                                                            };
                                                            match submit_runtime_commit_and_fetch_without_wait(
                                                                &mut data_queue_runtime,
                                                                commit_input,
                                                                readiness,
                                                            ) {
                                                                Ok(_) => {
                                                                    completion_trace
                                                                        .record_completion_submitted(
                                                                            q_id, tag, result,
                                                                        );
                                                                }
                                                                Err(error) => {
                                                                    io_loop_failure_class = UblkDataQueueIoLoopFailureClass::CompletionSubmitFailed;
                                                                    io_loop_errno = error.errno();
                                                                    progress(format_args!("ublk shutdown completion submission failed: {error:?}"));
                                                                    completion_trace
                                                                        .record_completion_submit_failed(
                                                                            q_id, tag, result,
                                                                        );
                                                                    break 'drain;
                                                                }
                                                            }
                                                        }
                                                    }
                                                    // Final drain sweep via TargetResetGuard.
                                                    // Drain any remaining CQEs and verify in-flight reaches zero.
                                                    // Aggregate barrier audit counters from all workers.
                                                    for worker in &data_workers {
                                                        barrier_audit_flush_count +=
                                                            worker.barrier_audit.flush_count;
                                                        barrier_audit_fua_write_count +=
                                                            worker.barrier_audit.fua_write_count;
                                                        barrier_audit_failed_count +=
                                                            worker.barrier_audit.failed_count;
                                                        barrier_audit_total_entries +=
                                                            worker.barrier_audit.total_entries();
                                                    }
                                                    let remaining = drain_deadline
                                                        .checked_duration_since(
                                                            std::time::Instant::now(),
                                                        )
                                                        .unwrap_or(
                                                            std::time::Duration::from_millis(100),
                                                        );
                                                    data_queue_runtime.drain_completions(remaining);
                                                    let residual = data_queue_runtime
                                                        .in_flight_counter()
                                                        .load();
                                                    if residual > 0 {
                                                        drain_hung_io_count = residual as u64;
                                                    }

                                                    if drain_timed_out || residual > 0 {
                                                        progress(format_args!(
                                                            "tidefs ublk-serve: WARNING shutdown drain timed out, {drain_hung_io_count} hung I/O request(s) uncleared"
                                                        ));
                                                    } else if io_loop_failure_class
                                                        == UblkDataQueueIoLoopFailureClass::None
                                                    {
                                                        progress(format_args!("tidefs ublk-serve: shutdown phase: drain complete ({drain_iterations} iterations, {drain_cqes_processed} CQEs processed, in-flight counter verified zero)"));
                                                    }

                                                    if writer_authority_loss.is_none() {
                                                        if let Err(error) =
                                                            backend.maintain_writer_authority()
                                                        {
                                                            progress(format_args!(
                                                                "tidefs ublk-serve: writer authority lost before final flush; backend fenced: {error}"
                                                            ));
                                                            writer_authority_loss =
                                                                Some(error.to_string());
                                                        }
                                                    }

                                                    if writer_authority_loss.is_some() {
                                                        progress(format_args!("tidefs ublk-serve: shutdown phase: writer authority is fenced; refusing final backend flush"));
                                                    } else if backend.is_read_only() {
                                                        progress(format_args!("tidefs ublk-serve: shutdown phase: read-only backend has no dirty data to flush"));
                                                    } else {
                                                        progress(format_args!("tidefs ublk-serve: shutdown phase: issuing final backend flush"));
                                                        let result = backend.final_flush().map_err(|error| error.to_string());
                                                        match &result {
                                                            Ok(()) => progress(format_args!("tidefs ublk-serve: shutdown phase: backend flush complete")),
                                                            Err(error) => progress(format_args!("tidefs ublk-serve: shutdown phase: final flush failed ({error})")),
                                                        }
                                                        final_flush = Some(result);
                                                    }
                                                }
                                            } else {
                                                if let Err(error) = sd_result {
                                                    start_dev_refusal_class =
                                                        Some(error.as_str().to_string());
                                                    start_dev_errno = error.errno();
                                                }
                                                io_loop_failure_class =
                                                    UblkDataQueueIoLoopFailureClass::StartDevFailed;
                                            }
                                        } else {
                                            start_dev_refusal_class =
                                                Some("data_queue_fetches_not_ready".to_string());
                                            io_loop_failure_class =
                                                UblkDataQueueIoLoopFailureClass::StartDevFailed;
                                        }
                                    } else {
                                        if let Err(error) = fetch_submission_result {
                                            fetch_req_submitted_commands =
                                                error.submitted_fetch_commands();
                                            start_dev_refusal_class =
                                                Some(error.as_str().to_string());
                                        }
                                        io_loop_failure_class =
                                            UblkDataQueueIoLoopFailureClass::FetchReqSubmissionFailed;
                                    }
                                } else {
                                    io_loop_failure_class =
                                        UblkDataQueueIoLoopFailureClass::DataQueueOpenFailed;
                                    if let Err(ref e) = data_queue_open_result {
                                        data_queue_open_errno = e.errno();
                                        data_queue_open_error_str = Some(e.as_str().to_string());
                                        start_dev_refusal_class = Some(e.as_str().to_string());
                                    }
                                }
                            } else {
                                io_loop_failure_class =
                                    UblkDataQueueIoLoopFailureClass::SetParamsFailed;
                                if let Err(ref e) = set_params_result {
                                    set_params_errno = e.errno();
                                    start_dev_refusal_class = Some(e.as_str().to_string());
                                }
                            }
                        } else {
                            io_loop_failure_class =
                                UblkDataQueueIoLoopFailureClass::ParameterBuildFailed;
                            start_dev_refusal_class = Some("parameter_build_failed".to_string());
                        }

                        // Never let an unclean delegated exit force-stop a live disk.
                        if require_no_openers
                            && start_dev_uring_cmd_completed
                            && !stop_dev_uring_cmd_completed
                        {
                            return Err(AppError::new(
                                "delegated ublk service ended without a safe stop; grant retained",
                            ));
                        }
                        // A failed takeover has not acquired a started carrier to delete.
                        if !from_reconnect || start_dev_uring_cmd_completed {
                            // Cleanup: STOP_DEV then DEL_DEV after I/O loop or on error
                            let stop_input = UblkControlStopDevInput::from_kernel_dev_id(
                                add_outcome.dev_info.dev_id,
                            );
                            if !stop_dev_attempted {
                                stop_dev_attempted = true;
                                match issue_stop_dev(control_device.as_fd(), stop_input) {
                                    Ok(_outcome) => {
                                        stop_dev_uring_cmd_completed = true;
                                        progress(format_args!(
                                            "ublk-serve: STOP_DEV ok dev={}",
                                            add_outcome.dev_info.dev_id
                                        ));
                                    }
                                    Err(e) => {
                                        progress(format_args!(
                                            "ublk-serve: STOP_DEV failed ({})",
                                            e.as_str()
                                        ));
                                    }
                                }
                            }
                            if let Some(slot) = fresh_slot_guard.as_ref().filter(|_| {
                                start_dev_uring_cmd_completed && io_loop_attempted && !shutdown_graceful
                            }) {
                                // The serving queue is gone. Retire only the exact dead
                                // slot, without joining its last external block reference.
                                // Do not set the report's synchronous deletion evidence.
                                if let Err(error) = slot.retire_dead(&control_device, Duration::ZERO) {
                                    progress(format_args!("ublk-serve: failed to retire lost serving queue: {error}"));
                                }
                            } else {
                                let del_input = UblkControlDelDevInput::from_kernel_dev_id(
                                    add_outcome.dev_info.dev_id,
                                );
                                del_dev_attempted = true;
                                let del_result = issue_del_dev(control_device.as_fd(), del_input);
                                ublk_device_pair_deleted = del_result.is_ok();
                                if let Err(error) = del_result {
                                    del_dev_errno = error.errno();
                                }
                            }
                        }
                    } else if let Err(error) = current_add_dev_result {
                        io_loop_failure_class = UblkDataQueueIoLoopFailureClass::AddDevFailed;
                        start_dev_refusal_class = Some(error.clone());
                        add_dev_error = Some(error);
                    }
                } else if current_probe_result.is_ok() {
                    io_loop_failure_class =
                        UblkDataQueueIoLoopFailureClass::RequiredFeaturesMissing;
                    start_dev_refusal_class = Some("required_features_missing".to_string());
                }
            }
            Err(error_class) => {
                inputs.control_open_result = Some(Err(error_class));
                io_loop_failure_class = UblkDataQueueIoLoopFailureClass::ControlOpenFailed;
                start_dev_refusal_class = Some("control_open_failed".to_string());
            }
        }
    }

    completion_trace.record_releases();
    completion_trace.write_if_enabled().map_err(|error| {
        AppError::new(format!("write ublk completion runtime artifact: {error}"))
    })?;
    let open_report = evaluate_ublk_control_open_preflight(&inputs);
    let fetch_req_all_queue_tag_slots_covered = fetch_req_submission_completed
        && fetch_req_required_commands > 0
        && fetch_req_submitted_commands == fetch_req_required_commands
        && fetch_req_required_commands
            == u32::from(add_dev_input.nr_hw_queues) * u32::from(add_dev_input.queue_depth)
        && fetch_req_first_qid == Some(0)
        && fetch_req_first_tag == Some(0)
        && fetch_req_last_qid == Some(add_dev_input.nr_hw_queues.saturating_sub(1))
        && fetch_req_last_tag == Some(add_dev_input.queue_depth.saturating_sub(1))
        && data_queue_runtime_live_at_start;
    let first_request_serviced = io_loop_commit_and_fetch_submitted > 0;
    let bounded_no_request_observed = poll_budget::idle(
        start_dev_uring_cmd_completed && io_loop_attempted,
        max_iterations,
        io_loop_completed_iterations,
        io_loop_cqes_processed,
        io_loop_failure_class == UblkDataQueueIoLoopFailureClass::None,
    );
    let first_request_observation = if first_request_serviced {
        "serviced_request"
    } else if bounded_no_request_observed {
        "bounded_no_request"
    } else if start_dev_uring_cmd_completed {
        "no_request_observation_missing"
    } else if start_dev_uring_cmd_attempted {
        "refused"
    } else {
        "not_started"
    }
    .to_string();
    let start_dev_state = if start_dev_uring_cmd_completed {
        "succeeded"
    } else if start_dev_uring_cmd_attempted {
        "refused"
    } else {
        "not_attempted"
    }
    .to_string();
    let started_export_admission_artifact = UblkStartedExportAdmissionArtifact {
        nr_hw_queues: add_dev_input.nr_hw_queues,
        queue_depth: add_dev_input.queue_depth,
        kernel_release: open_report.kernel_release,
        host_preflight_admitted: open_report.admission_class
            != UblkControlOpenAdmissionClass::Refused,
        control_open_attempted: open_report.control_open_attempted,
        control_opened: open_report.control_opened,
        control_open_error_class: open_report
            .control_open_error_class
            .map(|error_class| error_class.as_str().to_string()),
        feature_probe_attempted,
        feature_probe_completed,
        feature_mask,
        required_features_available,
        add_dev_attempted,
        add_dev_completed,
        add_dev_dev_id,
        set_params_attempted,
        set_params_completed,
        set_params_block_size_bytes,
        set_params_block_count,
        set_params_dev_sectors,
        set_params_errno,
        data_queue_open_attempted,
        data_queue_opened,
        data_queue_path: data_queue_path_for_artifact,
        data_queue_runtime_live_at_start,
        data_queue_open_errno,
        fetch_req_submission_attempted,
        fetch_req_submission_completed,
        fetch_req_required_commands,
        fetch_req_submitted_commands,
        fetch_req_all_queue_tag_slots_covered,
        fetch_req_first_qid,
        fetch_req_first_tag,
        fetch_req_last_qid,
        fetch_req_last_tag,
        start_dev_attempted: start_dev_uring_cmd_attempted,
        start_dev_succeeded: start_dev_uring_cmd_completed,
        start_dev_state,
        start_dev_refusal_class,
        start_dev_errno,
        service_loop_owned: start_dev_uring_cmd_completed
            && data_queue_runtime_live_at_start
            && fetch_req_all_queue_tag_slots_covered,
        service_loop_attempted: io_loop_attempted,
        service_loop_completed_iterations: io_loop_completed_iterations,
        idle_poll_limit: max_iterations.filter(|_| bounded_no_request_observed),
        service_loop_cqes_processed: io_loop_cqes_processed,
        first_request_observation,
        first_request_serviced,
        bounded_no_request_observed,
        commit_and_fetch_submitted: io_loop_commit_and_fetch_submitted,
        shutdown_graceful,
        drain_cqes_processed,
        drain_iterations,
        drain_timed_out,
        drain_hung_io_count,
        final_flush_completed: matches!(final_flush, Some(Ok(()))),
        stop_dev_attempted,
        stop_dev_succeeded: stop_dev_uring_cmd_completed,
        del_dev_attempted,
        del_dev_succeeded: ublk_device_pair_deleted,
        del_dev_errno,
        ..UblkStartedExportAdmissionArtifact::default()
    };
    let started_export_admission_artifact_path = started_export_admission_artifact
        .write_if_enabled()
        .map_err(|error| {
            AppError::new(format!(
                "write ublk started-export admission runtime artifact: {error}"
            ))
        })?;
    let started_export_admission_artifact_written =
        started_export_admission_artifact_path.is_some();

    let report = UblkDataQueueIoLoopReport {
        fresh_allocation_refused,
        add_dev_error,
        start_dev_uring_cmd_attempted,
        start_dev_uring_cmd_completed,
        ublk_device_pair_created,
        ublk_device_pair_deleted,
        io_loop_attempted,
        io_loop_completed_iterations,
        io_loop_cqes_processed,
        io_loop_commit_and_fetch_submitted,
        io_loop_failure_class,
        io_loop_errno,
        image_bytes_read,
        image_bytes_written,
        image_read_ops_completed,
        image_write_ops_completed,
        image_flush_ops,
        image_discard_ops,
        image_write_zeroes_ops,
        io_uring_queue_processed,
        shutdown_graceful,
        drain_cqes_processed,
        drain_iterations,
        drain_timed_out,
        drain_hung_io_count,
        final_flush,
        stop_dev_uring_cmd_completed,
        set_params_errno,
        data_queue_open_errno,
        data_queue_open_error_str,
        barrier_audit_flush_count,
        barrier_audit_fua_write_count,
        barrier_audit_failed_count,
        barrier_audit_total_entries,
        started_export_admission_artifact_path,
        started_export_admission_artifact_written,
    };
    if let Some(removed) = unpublished_removed {
        *removed = ublk_device_pair_deleted;
    }
    if let Some(e) = receipt_error {
        return Err(AppError::new(format!("ublk device readiness: {e}")));
    }
    if let Some(error) = writer_authority_loss {
        return Err(AppError::new(format!(
            "clustered writer authority lost after ublk teardown: {error}"
        )));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_backend::BlockVolumeStorageBackend;
    use crate::ublk_control_open::UblkDataQueueIoLoopReport;
    use crate::LINUX_SECTOR_SIZE_BYTES;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tidefs_block_volume_adapter_core::{
        BlockVolumeCompletionClass, BlockVolumeFileImage, BlockVolumeGeometryRecord, BlockVolumeId,
        BlockVolumeRequestClass,
    };
    use tidefs_ublk_abi::UblkSrvIoCmd;

    fn test_geometry() -> BlockVolumeGeometryRecord {
        BlockVolumeGeometryRecord::new(BlockVolumeId::new(301_900), 4096, 64, 1)
    }

    fn test_image() -> (tempfile::TempDir, BlockVolumeFileImage) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.img");
        let image =
            BlockVolumeFileImage::create_zeroed(&path, test_geometry()).expect("create test image");
        (dir, image)
    }

    fn completed_read_entry(byte_count: usize) -> DataQueueWorkerResultEntry {
        DataQueueWorkerResultEntry {
            tag: 7,
            request_class: BlockVolumeRequestClass::Read,
            completion_class: BlockVolumeCompletionClass::Completed,
            io_cmd: UblkSrvIoCmd {
                q_id: 0,
                tag: 7,
                result: UBLK_IO_RES_OK,
                addr_or_zone_append_lba: 0,
            },
            byte_count,
        }
    }

    #[test]
    fn user_copy_stages_only_the_requested_prefix_of_bounded_scratch() {
        let worker = DataQueueWorker::new(0, test_geometry());
        let mut scratch = Vec::new();
        let mut desc = UblkSrvIoDesc {
            op_flags: u32::from(UBLK_IO_OP_WRITE),
            count_or_zones: 16,
            start_sector: 0,
            addr: 0,
        };
        let limit = 8192;
        transfer_scratch(&mut scratch, &worker, &desc, limit)
            .unwrap()
            .fill(0xa5);
        let original = scratch.as_ptr();
        desc.count_or_zones = 24;
        assert_eq!(
            transfer_scratch(&mut scratch, &worker, &desc, limit),
            Err(DataQueueWorkerError::PayloadBufferTooShort)
        );
        desc.count_or_zones = 7;
        assert_eq!(
            transfer_scratch(&mut scratch, &worker, &desc, limit),
            Err(DataQueueWorkerError::SectorRangeNotBlockAligned)
        );
        desc.count_or_zones = 0;
        assert!(transfer_scratch(&mut scratch, &worker, &desc, limit)
            .unwrap()
            .is_empty());
        desc.op_flags = u32::from(UBLK_IO_OP_READ);
        desc.count_or_zones = 8;
        let small = transfer_scratch(&mut scratch, &worker, &desc, limit).unwrap();
        assert_eq!(small.len(), 4096);
        assert_eq!(small.as_ptr(), original);
        assert!(small.iter().all(|byte| *byte == 0xa5));
        assert_eq!(scratch.len(), limit as usize);
    }

    #[test]
    fn completed_read_payload_uses_kernel_request_length() {
        let read_buf = vec![0x5a; 4096];
        let entry = completed_read_entry(512);
        let payload = completed_read_payload(&read_buf, &entry).expect("read payload");
        assert_eq!(payload.len(), 512);
        assert!(payload.iter().all(|byte| *byte == 0x5a));
    }

    #[test]
    fn reconnect_skips_fresh_add_dev_and_set_params_setup() {
        assert!(!should_issue_fresh_device_setup(true));
        assert!(should_issue_fresh_device_setup(false));
    }

    #[test]
    fn direct_read_user_copy_passes_the_original_bytes_and_rejects_short_writes() {
        let payload = vec![0x4c; 4096];
        let ptr = payload.as_ptr();
        assert!(write_read_delivery(&payload, |bytes| {
            assert_eq!(bytes.as_ptr(), ptr);
            assert_eq!(bytes, payload.as_slice());
            Ok(bytes.len())
        }).is_ok());
        for result in [Ok(4095), Err(io::Error::from_raw_os_error(libc::EINTR))] {
            assert_eq!(write_read_delivery(&payload, |_| result),
                Err(DataQueueWorkerError::BackingStoreError(-libc::EIO)));
        }
    }

    #[test]
    fn completed_read_payload_rejects_short_internal_buffer() {
        let read_buf = vec![0; 512];
        let entry = completed_read_entry(4096);
        let err = completed_read_payload(&read_buf, &entry).expect_err("short payload");
        assert_eq!(err, DataQueueWorkerError::PayloadBufferTooShort);
    }

    /// Verify that the shutdown flag gated by the live I/O loop causes
    /// gracefule exit (the boundary function with max_iterations doesn't use
    /// the shutdown flag; this test documents that contract).
    #[test]
    fn bounded_loop_runs_without_shutdown_flag_side_effects() {
        let (dir, mut image) = test_image();
        let _report = run_ublk_data_queue_io_loop_boundary(None, 1, &mut image, false, 1, 16, 30)
            .expect("io loop boundary");
        // The boundary function passes None for shutdown internally;
        // the report should show no shutdown activity.
        let _ = dir.close();
    }

    #[test]
    fn live_device_path_honors_a_pending_shutdown() {
        if std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref() != Ok("1") {
            return;
        }
        let (_dir, mut image) = test_image();
        let shutdown = Arc::new(AtomicBool::new(true));
        let report = run_ublk_live_device(None, &mut image, shutdown, false, 1, 16, 3)
            .expect("start and close the isolated live device");
        assert!(report.shutdown_graceful && report.ublk_device_pair_deleted);
    }

    #[test]
    fn read_only_backend_sets_kernel_device_attribute() {
        let geometry = test_geometry();
        let report = build_ublk_parameter_spec_report_with_geometry(geometry, 1, 16, true)
            .expect("build read-only ublk parameters");

        assert_ne!(
            report.params.basic.attrs & tidefs_ublk_abi::UBLK_ATTR_READ_ONLY,
            0
        );
    }

    /// Verify that a non-shutdown I/O loop (bounded iteration) correctly
    /// reports shutdown_graceful as false and drain fields at zero.
    #[test]
    fn bounded_loop_without_shutdown_reports_no_shutdown_fields() {
        let (dir, mut image) = test_image();
        let report = run_ublk_data_queue_io_loop_boundary(None, 10, &mut image, false, 1, 16, 30)
            .expect("io loop boundary");

        // In bounded mode, shutdown is None internally, so no shutdown occurs
        assert!(!report.shutdown_graceful);
        assert_eq!(report.drain_cqes_processed, 0);
        assert_eq!(report.drain_iterations, 0);
        assert!(!report.drain_timed_out);
        assert_eq!(report.drain_hung_io_count, 0);
        assert!(report.final_flush.is_none());

        drop(image);
        let _ = dir.close();
    }

    #[test]
    fn unstarted_report_does_not_claim_shutdown_or_hide_uncertainty() {
        // Verify that the report struct defaults work for non-shutdown scenarios
        let report = UblkDataQueueIoLoopReport {
            fresh_allocation_refused: false,
            add_dev_error: None,
            start_dev_uring_cmd_attempted: false,
            start_dev_uring_cmd_completed: false,
            ublk_device_pair_created: false,
            ublk_device_pair_deleted: false,
            io_loop_attempted: false,
            io_loop_completed_iterations: 0,
            io_loop_cqes_processed: 0,
            io_loop_commit_and_fetch_submitted: 0,
            io_loop_failure_class:
                crate::ublk_control_open::UblkDataQueueIoLoopFailureClass::HostNotAdmitted,
            io_loop_errno: None,
            image_bytes_read: 0,
            image_bytes_written: 0,
            image_read_ops_completed: 0,
            image_write_ops_completed: 0,
            image_flush_ops: 0,
            image_discard_ops: 0,
            image_write_zeroes_ops: 0,
            io_uring_queue_processed: false,
            shutdown_graceful: false,
            drain_cqes_processed: 0,
            drain_iterations: 0,
            drain_timed_out: false,
            drain_hung_io_count: 0,
            final_flush: None,
            stop_dev_uring_cmd_completed: false,
            set_params_errno: None,
            data_queue_open_errno: None,
            data_queue_open_error_str: None,
            barrier_audit_flush_count: 0,
            barrier_audit_fua_write_count: 0,
            barrier_audit_failed_count: 0,
            barrier_audit_total_entries: 0,
            started_export_admission_artifact_path: None,
            started_export_admission_artifact_written: false,
        };
        assert!(!report.shutdown_graceful);
        assert!(!report.drain_timed_out);
        assert!(report.final_flush.is_none());
        let mut refused = report.clone();
        refused.io_loop_failure_class = UblkDataQueueIoLoopFailureClass::AddDevFailed;
        refused.add_dev_error = Some("allocation lock contended".into());
        assert!(matches!(finish_named_device(refused.clone(), false, true),
            Err(NamedUblkError::Carrier(_))));
        refused.fresh_allocation_refused = true;
        assert!(matches!(finish_named_device(refused.clone(), false, true),
            Err(NamedUblkError::StartupRefused(error))
                if error.to_string().contains("allocation lock contended")));
        assert!(matches!(finish_named_device(refused.clone(), false, false),
            Err(NamedUblkError::Carrier(_))));
        refused.start_dev_uring_cmd_attempted = true;
        assert!(matches!(finish_named_device(refused, false, true),
            Err(NamedUblkError::Carrier(_))));
        let mut removed = report;
        removed.ublk_device_pair_created = true;
        removed.ublk_device_pair_deleted = true;
        removed.io_loop_failure_class = UblkDataQueueIoLoopFailureClass::DataQueueOpenFailed;
        removed.data_queue_open_error_str = Some("data_queue_open_errno".into());
        removed.data_queue_open_errno = Some(libc::EIO);
        assert!(matches!(finish_named_device(removed.clone(), false, true),
            Err(NamedUblkError::StartupRefused(error))
                if error.to_string().contains("Input/output error")));
        assert!(matches!(finish_named_device(removed.clone(), false, false),
            Err(NamedUblkError::Carrier(_))));
        removed.ublk_device_pair_deleted = false;
        assert!(matches!(finish_named_device(removed.clone(), false, true),
            Err(NamedUblkError::Carrier(_))));
        removed.ublk_device_pair_deleted = true;
        removed.start_dev_uring_cmd_attempted = true;
        removed.io_loop_failure_class = UblkDataQueueIoLoopFailureClass::StartDevFailed;
        assert!(matches!(finish_named_device(removed, false, true),
            Err(NamedUblkError::Carrier(_))));
    }

    #[test]
    fn clean_close_result_requires_every_writable_shutdown_boundary() {
        let mut report = UblkDataQueueIoLoopReport {
            fresh_allocation_refused: false,
            add_dev_error: None,
            start_dev_uring_cmd_attempted: true,
            start_dev_uring_cmd_completed: true,
            ublk_device_pair_created: true,
            ublk_device_pair_deleted: true,
            io_loop_attempted: true,
            io_loop_completed_iterations: 42,
            io_loop_cqes_processed: 84,
            io_loop_commit_and_fetch_submitted: 42,
            io_loop_failure_class: crate::ublk_control_open::UblkDataQueueIoLoopFailureClass::None,
            io_loop_errno: None,
            image_bytes_read: 1024,
            image_bytes_written: 2048,
            image_read_ops_completed: 5,
            image_write_ops_completed: 10,
            image_flush_ops: 1,
            image_discard_ops: 0,
            image_write_zeroes_ops: 0,
            io_uring_queue_processed: false,
            shutdown_graceful: true,
            drain_cqes_processed: 4,
            drain_iterations: 2,
            drain_timed_out: false,
            drain_hung_io_count: 0,
            final_flush: Some(Ok(())),
            stop_dev_uring_cmd_completed: true,
            set_params_errno: None,
            data_queue_open_errno: None,
            data_queue_open_error_str: None,
            barrier_audit_flush_count: 0,
            barrier_audit_fua_write_count: 0,
            barrier_audit_failed_count: 0,
            barrier_audit_total_entries: 0,
            started_export_admission_artifact_path: None,
            started_export_admission_artifact_written: false,
        };
        assert!(report.shutdown_graceful);
        assert_eq!(report.drain_cqes_processed, 4);
        assert_eq!(report.drain_iterations, 2);
        assert!(!report.drain_timed_out);
        assert_eq!(report.final_flush, Some(Ok(())));
        assert!(report.clean_close_result(false).is_ok());

        report.ublk_device_pair_created = false;
        let error = report
            .clean_close_result(false)
            .expect_err("missing ublk device ownership must refuse clean close");
        assert!(error.contains("ublk device pair was not created"));

        report.ublk_device_pair_created = true;
        report.start_dev_uring_cmd_completed = false;
        let error = report
            .clean_close_result(false)
            .expect_err("missing service-loop start must refuse clean close");
        assert!(error.contains("ublk service loop did not start under daemon ownership"));

        report.start_dev_uring_cmd_completed = true;
        // A later sweep may retire every tag, and STOP/DEL and the final
        // flush may all succeed. None resolve a failed wait or submission.
        for failure in [
            UblkDataQueueIoLoopFailureClass::IoLoopErrno,
            UblkDataQueueIoLoopFailureClass::CompletionSubmitFailed,
        ] {
            report.io_loop_failure_class = failure;
            for read_only in [true, false] {
                let error = report.clean_close_result(read_only).unwrap_err();
                assert!(error.contains(failure.as_str()));
            }
        }

        report.io_loop_failure_class = UblkDataQueueIoLoopFailureClass::None;
        report.shutdown_graceful = false;
        let error = report
            .clean_close_result(false)
            .expect_err("non-graceful shutdown must refuse clean close");
        assert!(error.contains("ublk service loop did not reach graceful shutdown"));

        report.shutdown_graceful = true;
        report.final_flush = Some(Err("unsettled write with no receipt".to_string()));
        let error = report
            .clean_close_result(false)
            .expect_err("failed final flush must refuse clean close");
        assert_eq!(error, "final writable backend flush did not complete: unsettled write with no receipt");
        assert!(report.clean_close_result(true).is_ok());

        report.final_flush = None;
        assert_eq!(report.clean_close_result(false).unwrap_err(),
                   "final writable backend flush did not complete");

        report.final_flush = Some(Ok(()));
        report.stop_dev_uring_cmd_completed = false;
        let error = report
            .clean_close_result(false)
            .expect_err("failed STOP_DEV must refuse clean close");
        assert!(error.contains("UBLK_CMD_STOP_DEV did not complete"));

        report.stop_dev_uring_cmd_completed = true;
        report.ublk_device_pair_deleted = false;
        let error = report
            .clean_close_result(false)
            .expect_err("failed DEL_DEV must refuse clean close");
        assert!(error.contains("UBLK_CMD_DEL_DEV did not remove the ublk device pair"));
    }

    #[test]
    fn shutdown_report_handles_drain_timeout_state() {
        let report = UblkDataQueueIoLoopReport {
            fresh_allocation_refused: false,
            add_dev_error: None,
            start_dev_uring_cmd_attempted: true,
            start_dev_uring_cmd_completed: true,
            ublk_device_pair_created: true,
            ublk_device_pair_deleted: true,
            io_loop_attempted: true,
            io_loop_completed_iterations: 100,
            io_loop_cqes_processed: 200,
            io_loop_commit_and_fetch_submitted: 100,
            io_loop_failure_class: crate::ublk_control_open::UblkDataQueueIoLoopFailureClass::None,
            io_loop_errno: None,
            image_bytes_read: 0,
            image_bytes_written: 4096,
            image_read_ops_completed: 0,
            image_write_ops_completed: 1,
            image_flush_ops: 0,
            image_discard_ops: 0,
            image_write_zeroes_ops: 0,
            io_uring_queue_processed: false,
            shutdown_graceful: true,
            drain_cqes_processed: 8,
            drain_iterations: 3,
            drain_timed_out: true,
            drain_hung_io_count: 2,
            final_flush: None,
            stop_dev_uring_cmd_completed: false,
            set_params_errno: None,
            data_queue_open_errno: None,
            data_queue_open_error_str: None,
            barrier_audit_flush_count: 0,
            barrier_audit_fua_write_count: 0,
            barrier_audit_failed_count: 0,
            barrier_audit_total_entries: 0,
            started_export_admission_artifact_path: None,
            started_export_admission_artifact_written: false,
        };
        assert!(report.shutdown_graceful);
        assert!(report.drain_timed_out);
        assert_eq!(report.drain_hung_io_count, 2);
        assert!(report.final_flush.is_none());
        assert!(report.ublk_device_pair_deleted); // DEL_DEV still happens after timeout
        let error = report
            .clean_close_result(false)
            .expect_err("timed-out drain must refuse clean close");
        assert!(error.contains("ublk shutdown drain left 2 hung request(s)"));
    }
}
