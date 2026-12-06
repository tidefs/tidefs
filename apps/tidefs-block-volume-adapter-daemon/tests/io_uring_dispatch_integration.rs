// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Integration tests for the io_uring dispatch path: create a tempfile
//! backing store, open a UblkIoUringDispatcher, submit read/write/flush ops,
//! reap completions via reap_ublk_completions(), and assert byte-level
//! correctness and accumulator counters.
//!
//! Gate: BLOCK_VOLUME_UBLK_IO_URING_DISPATCH_GATE_OW_301M

use std::io::Write;
use std::os::fd::AsFd;
use tempfile::tempfile;

use tidefs_block_volume_adapter_core::{BlockVolumeGeometryRecord, BlockVolumeId};
use tidefs_block_volume_adapter_daemon::ublk_completion::reap_ublk_completions;
use tidefs_block_volume_adapter_daemon::ublk_io::{
    dispatch_ublk_io_descriptor, io_desc, UblkIoDispatchError,
};
use tidefs_block_volume_adapter_daemon::ublk_io_uring::UblkIoUringDispatcher;
use tidefs_ublk_abi::{UblkSrvIoDesc, UBLK_IO_OP_FLUSH, UBLK_IO_OP_READ, UBLK_IO_RES_OK};

const BLOCK_SIZE: usize = 4096;
const SECTORS_PER_BLOCK: u32 = (BLOCK_SIZE / 512) as u32;

fn geometry(block_count: usize) -> BlockVolumeGeometryRecord {
    BlockVolumeGeometryRecord::new(BlockVolumeId::new(9001), BLOCK_SIZE, block_count, 1)
}

fn create_backing_file(size_bytes: usize) -> std::fs::File {
    let mut f = tempfile().expect("tempfile");
    f.set_len(size_bytes as u64).expect("ftruncate");
    f.flush().expect("flush");
    f
}

fn read_desc(block: usize) -> UblkSrvIoDesc {
    io_desc(
        UBLK_IO_OP_READ,
        0,
        (block * SECTORS_PER_BLOCK as usize) as u64,
        SECTORS_PER_BLOCK,
        0x2000_0000,
    )
}

// ── 1. Dispatcher setup ──────────────────────────────────────────────

#[test]
fn dispatcher_new_with_tempfile_fd_succeeds() {
    let file = create_backing_file(BLOCK_SIZE * 16);
    let dispatcher = UblkIoUringDispatcher::new(file.as_fd());
    assert!(
        dispatcher.is_ok(),
        "dispatcher new should succeed with valid fd"
    );
}

#[test]
fn dispatcher_starts_with_zero_counters() {
    let file = create_backing_file(BLOCK_SIZE * 16);
    let d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");
    assert_eq!(d.bytes_read, 0);
    assert_eq!(d.bytes_written, 0);
    assert_eq!(d.completed_ops, 0);
    assert_eq!(d.error_ops, 0);
    assert_eq!(d.read_ops, 0);
    assert_eq!(d.write_ops, 0);
    assert_eq!(d.flush_ops, 0);
}

// ── 2. write_at + read_at round-trip ─────────────────────────────────

#[test]
fn write_then_read_single_block_roundtrip() {
    let file = create_backing_file(BLOCK_SIZE * 16);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

    let payload: Vec<u8> = (0..BLOCK_SIZE).map(|i| (i % 251) as u8).collect();
    let mut read_buf = vec![0u8; BLOCK_SIZE];

    d.write_at(0, &payload).expect("write_at block 0");
    assert_eq!(d.write_ops, 1);
    assert_eq!(d.bytes_written, BLOCK_SIZE as u64);

    d.flush().expect("flush");
    assert_eq!(d.flush_ops, 1);

    d.read_at(0, &mut read_buf).expect("read_at block 0");
    assert_eq!(d.read_ops, 1);
    assert_eq!(d.bytes_read, BLOCK_SIZE as u64);

    assert_eq!(&read_buf[..], &payload[..]);
    assert_eq!(d.completed_ops, 3);
    assert_eq!(d.error_ops, 0);
}

// ── 3. dispatch_ublk_io_descriptor read path ─────────────────────────

#[test]
fn backing_outlives_the_callers_file() {
    use std::os::unix::fs::FileExt;
    use tidefs_ublk_abi::{UBLK_IO_F_FUA, UBLK_IO_OP_WRITE};
    let (mut ring, witness) = {
        let file = create_backing_file(BLOCK_SIZE);
        (
            UblkIoUringDispatcher::new(file.as_fd()).unwrap(),
            file.try_clone().unwrap(),
        )
    };
    ring.write_at(0, b"kept").unwrap();
    let barrier = io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 0, 0);
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut ring, barrier, geometry(1), None),
        Ok(0)
    );
    let mut bytes = [0; 4];
    witness.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(&bytes, b"kept");
    assert_eq!((ring.bytes_written, ring.flush_ops), (4, 1));
}

#[test]
fn direct_empty_fua_flushes_once_without_data_io() {
    use std::os::unix::fs::FileExt;
    use tidefs_ublk_abi::{UBLK_IO_F_FUA, UBLK_IO_OP_WRITE};
    let file = create_backing_file(BLOCK_SIZE);
    file.write_all_at(b"kept", 0).unwrap();
    let mut ring = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let empty = |start, flags| io_desc(UBLK_IO_OP_WRITE, flags, start, 0, 0);
    for (desc, err) in [
        (empty(0, 0), UblkIoDispatchError::ZeroLengthDataOperation),
        (
            empty(1, UBLK_IO_F_FUA),
            UblkIoDispatchError::ZeroLengthDataOperation,
        ),
        (
            empty(0, UBLK_IO_F_FUA | (1 << 31)),
            UblkIoDispatchError::UnsupportedFlags,
        ),
    ] {
        assert_eq!(
            dispatch_ublk_io_descriptor(&mut ring, desc, geometry(1), None),
            Err(err)
        );
    }
    assert_eq!((ring.completed_ops, ring.queue_processed()), (0, false));
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut ring, empty(0, UBLK_IO_F_FUA), geometry(1), None),
        Ok(0)
    );
    assert_eq!(
        (
            ring.completed_ops,
            ring.flush_ops,
            ring.write_ops,
            ring.bytes_written
        ),
        (1, 1, 0, 0)
    );
    let mut actual = [0; 4];
    file.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(&actual, b"kept");
}

#[test]
fn direct_empty_fua_preserves_access_and_flush_errors() {
    use std::os::unix::net::UnixStream;
    use tidefs_ublk_abi::{UBLK_IO_F_FUA, UBLK_IO_OP_WRITE};
    let desc = io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 0, 0);
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let ro = std::fs::File::open(tmp.path()).unwrap();
    let mut reader = UblkIoUringDispatcher::new(ro.as_fd()).unwrap();
    use tidefs_block_volume_adapter_daemon::ublk_io_uring::UblkIoUringDispatcherError::BackingStoreError;
    let expected = UblkIoDispatchError::IoUring(BackingStoreError(-libc::EBADF));
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut reader, desc, geometry(1), None),
        Err(expected)
    );
    assert!(!reader.queue_processed());
    // Append mode cannot redirect a write that carries no data.
    let append = std::fs::OpenOptions::new()
        .append(true)
        .open(tmp.path())
        .unwrap();
    let mut append_ring = UblkIoUringDispatcher::new(append.as_fd()).unwrap();
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut append_ring, desc, geometry(1), None),
        Ok(0)
    );
    assert_eq!(
        (
            append_ring.flush_ops,
            append_ring.write_ops,
            append.metadata().unwrap().len()
        ),
        (1, 0, 0)
    );
    let (a, _b) = UnixStream::pair().unwrap();
    let mut failed = UblkIoUringDispatcher::new(a.as_fd()).unwrap();
    let flush_error = failed.flush().unwrap_err();
    let mut scratch = [0xa7; 4];
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut failed, desc, geometry(1), Some(&mut scratch)),
        Err(UblkIoDispatchError::IoUring(flush_error))
    );
    assert_eq!(
        (
            failed.error_ops,
            failed.write_ops,
            failed.flush_ops,
            scratch
        ),
        (2, 0, 0, [0xa7; 4])
    );
}

#[test]
fn queue_empty_fua_checks_write_access_before_issuing_flush() {
    use tidefs_block_volume_adapter_daemon::{DataQueueWorker, DataQueueWorkerError};
    use tidefs_ublk_abi::{UBLK_IO_F_FUA, UBLK_IO_OP_WRITE};
    let temp = tempfile::NamedTempFile::new().unwrap();
    let ro = std::fs::File::open(temp.path()).unwrap();
    let mut ring = UblkIoUringDispatcher::new(ro.as_fd()).unwrap();
    let mut worker = DataQueueWorker::new(0, geometry(1));
    let desc = io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, 0, 0, 0);
    assert_eq!(
        worker
            .process_one_io_uring(&mut ring, 0, &desc, None, None)
            .unwrap_err(),
        DataQueueWorkerError::BackingStoreError(-libc::EBADF)
    );
    assert!(!ring.queue_processed());
    assert_eq!(
        (worker.write_ops, worker.error_ops, worker.completed_ops),
        (0, 1, 0)
    );
    let mut rw_ring = UblkIoUringDispatcher::new(temp.as_file().as_fd()).unwrap();
    let entry = worker
        .process_one_io_uring(&mut rw_ring, 1, &desc, None, None)
        .unwrap();
    assert_eq!((entry.io_cmd.result, entry.byte_count), (0, 0));
    assert_eq!(
        (rw_ring.write_ops, rw_ring.flush_ops, rw_ring.bytes_written),
        (0, 1, 0)
    );
}

#[test]
fn descriptor_projection_refuses_partial_sectors_before_io() {
    use std::os::unix::fs::FileExt;
    use tidefs_ublk_abi::{
        UBLK_IO_F_FUA, UBLK_IO_OP_DISCARD, UBLK_IO_OP_WRITE, UBLK_IO_OP_WRITE_ZEROES,
    };
    let file = create_backing_file(4096);
    file.write_all_at(&[0x42; 4096], 0).unwrap();
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let geo = BlockVolumeGeometryRecord::new(BlockVolumeId::new(1), 768, 4, 1);
    let mut buf = [0x5e; 768];
    for (op, flags) in [
        (UBLK_IO_OP_WRITE, UBLK_IO_F_FUA),
        (UBLK_IO_OP_READ, 0),
        (UBLK_IO_OP_DISCARD, 0),
        (UBLK_IO_OP_WRITE_ZEROES, 0),
    ] {
        let data = op == UBLK_IO_OP_READ || op == UBLK_IO_OP_WRITE;
        let r = dispatch_ublk_io_descriptor(
            &mut d,
            io_desc(op, flags, 1, 1, if data { 0x2000_0000 } else { 0 }),
            geo,
            if data { Some(&mut buf) } else { None },
        );
        assert_eq!(
            (r, d.completed_ops),
            (Err(UblkIoDispatchError::SectorRangeNotBlockAligned), 0)
        );
    }
    let mut actual = [0; 4096];
    file.read_exact_at(&mut actual, 0).unwrap();
    assert!(actual.iter().all(|&b| b == 0x42));
    assert!(buf.iter().all(|&b| b == 0x5e));
}

#[test]
fn descriptor_projection_three_sectors_name_the_final_block() {
    use std::os::unix::fs::FileExt;
    use tidefs_ublk_abi::{UBLK_IO_F_FUA, UBLK_IO_OP_WRITE};
    let file = create_backing_file(4608);
    file.write_all_at(&[0xab; 4608], 0).unwrap();
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let geo = BlockVolumeGeometryRecord::new(BlockVolumeId::new(1), 1536, 3, 1);
    let mut payload = [0x7d; 1536];
    let write = |sector| io_desc(UBLK_IO_OP_WRITE, UBLK_IO_F_FUA, sector, 3, 0x2000_0000);
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut d, write(6), geo, Some(&mut payload)),
        Ok(1536)
    );
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut d, write(9), geo, Some(&mut payload)),
        Err(UblkIoDispatchError::OutOfRange)
    );
    assert_eq!((d.bytes_written, d.flush_ops), (1536, 1));
    let mut actual = [0; 4608];
    file.read_exact_at(&mut actual, 0).unwrap();
    assert!(actual[..3072].iter().all(|&b| b == 0xab));
    assert_eq!(&actual[3072..], &payload);
    assert_eq!(file.metadata().unwrap().len(), 4608);
}

#[test]
fn descriptor_window_uses_only_the_requested_block() {
    use std::os::unix::fs::FileExt;
    use tidefs_ublk_abi::{UBLK_IO_F_FUA, UBLK_IO_OP_WRITE};
    let file = create_backing_file(BLOCK_SIZE * 3);
    file.write_all_at(&vec![0x4c; 3 * BLOCK_SIZE], 0).unwrap();
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let geo = geometry(3);
    let mut read = vec![0xaa; 2 * BLOCK_SIZE];
    let r = dispatch_ublk_io_descriptor(&mut d, read_desc(1), geo, Some(&mut read));
    let write = io_desc(
        UBLK_IO_OP_WRITE,
        UBLK_IO_F_FUA,
        SECTORS_PER_BLOCK as u64,
        SECTORS_PER_BLOCK,
        0x2000_0000,
    );
    let mut payload = vec![0x5e; 2 * BLOCK_SIZE];
    payload[BLOCK_SIZE..].fill(0x33);
    let w = dispatch_ublk_io_descriptor(&mut d, write, geo, Some(&mut payload));
    assert_eq!((r, w), (Ok(BLOCK_SIZE), Ok(BLOCK_SIZE)));
    assert!(read[..BLOCK_SIZE].iter().all(|&b| b == 0x4c));
    assert!(read[BLOCK_SIZE..].iter().all(|&b| b == 0xaa));
    let mut disk = vec![0; 3 * BLOCK_SIZE];
    file.read_exact_at(&mut disk, 0).unwrap();
    assert!(disk[..BLOCK_SIZE]
        .iter()
        .chain(&disk[2 * BLOCK_SIZE..])
        .all(|&b| b == 0x4c));
    assert!(disk[BLOCK_SIZE..2 * BLOCK_SIZE].iter().all(|&b| b == 0x5e));
    assert_eq!(
        (d.bytes_read, d.bytes_written, d.flush_ops),
        (BLOCK_SIZE as u64, BLOCK_SIZE as u64, 1)
    );
}

#[test]
fn descriptor_window_refuses_short_buffers_before_io() {
    use std::os::unix::fs::FileExt;
    use tidefs_ublk_abi::{UBLK_IO_F_FUA, UBLK_IO_OP_WRITE};
    let file = create_backing_file(BLOCK_SIZE);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let write = io_desc(
        UBLK_IO_OP_WRITE,
        UBLK_IO_F_FUA,
        0,
        SECTORS_PER_BLOCK,
        0x2000_0000,
    );
    let mut dst = [0x88];
    let mut src = [0x42];
    let denied = Err(UblkIoDispatchError::BufferTooSmall {
        expected: BLOCK_SIZE,
        available: 1,
    });
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut d, read_desc(0), geometry(1), Some(&mut dst)),
        denied
    );
    assert_eq!(
        dispatch_ublk_io_descriptor(&mut d, write, geometry(1), Some(&mut src)),
        denied
    );
    let mut actual = [0xff];
    file.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(
        (
            dst,
            actual,
            d.completed_ops,
            d.flush_ops,
            d.queue_processed()
        ),
        ([0x88], [0], 0, 0, false)
    );
}

#[test]
fn dispatch_descriptor_read_returns_correct_data() {
    let file = create_backing_file(BLOCK_SIZE * 16);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");
    let geo = geometry(16);

    let wpayload: Vec<u8> = (0..BLOCK_SIZE).map(|i| (i % 256) as u8).collect();
    let mut rbuf = vec![0u8; BLOCK_SIZE];

    // Write data at block 1 via the blocking API
    d.write_at(BLOCK_SIZE as u64, &wpayload).expect("write");
    d.flush().expect("flush");

    // Read via dispatch_ublk_io_descriptor
    let n = dispatch_ublk_io_descriptor(&mut d, read_desc(1), geo, Some(&mut rbuf))
        .expect("read dispatch");

    assert_eq!(n, BLOCK_SIZE);
    assert_eq!(&rbuf[..], &wpayload[..]);
    assert_eq!(d.read_ops, 1);
    assert_eq!(d.bytes_read, BLOCK_SIZE as u64);
}

// Deferred operations have no caller-owned data buffer.

#[test]
fn blocking_ops_leave_a_batch_completion_for_its_owner() {
    use tidefs_block_volume_adapter_daemon::ublk_io_uring::UblkIoCompletionResult;
    let file = create_backing_file(BLOCK_SIZE);
    let mut ring = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let first = ring.submit_flush().unwrap();
    ring.submit_and_wait(1).unwrap(); // ready but not reaped by the batch caller
    let flush = ring.flush();
    assert_eq!(
        ring.reap_completions(),
        [UblkIoCompletionResult::Flush { tag: first }],
        "blocking flush stole the pending completion"
    );
    assert_eq!(flush.unwrap_err().linux_errno(), -libc::EBUSY);

    let second = ring.submit_flush().unwrap(); // queued, not yet submitted
    let mut dst = [0x73; 16];
    assert_eq!(
        ring.read_at(0, &mut dst).unwrap_err().linux_errno(),
        -libc::EBUSY
    );
    assert_eq!(
        ring.write_at(0, &[0x65; 16]).unwrap_err().linux_errno(),
        -libc::EBUSY
    );
    assert_eq!(dst, [0x73; 16]);
    assert_eq!(ring.inflight_count(), 1);
    ring.submit_and_wait(1).unwrap();
    assert_eq!(
        ring.reap_completions(),
        [UblkIoCompletionResult::Flush { tag: second }]
    );
    assert_eq!((ring.read_ops, ring.write_ops, ring.flush_ops), (0, 0, 2));
    let mut backing = [0xff; 16];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut backing, 0).unwrap();
    assert_eq!(backing, [0; 16]);
    assert_eq!(ring.write_at(0, &[0x65; 16]).unwrap(), 16);
    assert_eq!(ring.read_at(0, &mut dst).unwrap(), 16);
    assert_eq!(dst, [0x65; 16]);
}

#[test]
fn buffer_free_batch_preserves_ranges_and_completion_tags() {
    use tidefs_block_volume_adapter_daemon::ublk_io_uring::UblkIoCompletionResult;
    let file = create_backing_file(BLOCK_SIZE * 5);
    let mut ring = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let mut expected = vec![0x6a; BLOCK_SIZE * 5];
    assert_eq!(ring.write_at(0, &expected).unwrap(), expected.len());
    let trim = ring
        .submit_discard(BLOCK_SIZE as u64, BLOCK_SIZE as u64)
        .unwrap();
    let zero = ring
        .submit_write_zeroes((3 * BLOCK_SIZE) as u64, (2 * BLOCK_SIZE) as u64)
        .unwrap();
    ring.submit_and_wait(2).unwrap();
    let completions = ring.reap_completions();
    assert_eq!(completions.len(), 2);
    assert!(completions.contains(&UblkIoCompletionResult::Discard { tag: trim }));
    assert!(completions.contains(&UblkIoCompletionResult::WriteZeroes { tag: zero }));
    let flush = ring.submit_flush().unwrap();
    ring.submit_and_wait(1).unwrap();
    let cmds = reap_ublk_completions(&mut ring, 7);
    assert_eq!(cmds.len(), 1);
    assert_eq!(
        (cmds[0].q_id, u64::from(cmds[0].tag), cmds[0].result),
        (7, flush, UBLK_IO_RES_OK)
    );
    assert_eq!(ring.inflight_count(), 0);
    expected[BLOCK_SIZE..2 * BLOCK_SIZE].fill(0);
    expected[3 * BLOCK_SIZE..].fill(0);
    let mut actual = vec![0; expected.len()];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut actual, 0).unwrap();
    assert!(
        actual == expected,
        "wrong backing bytes after batched ranges"
    );
    assert_eq!(file.metadata().unwrap().len(), expected.len() as u64);
}

// ── 6. Flush-only reap ───────────────────────────────────────────────

#[test]
fn flush_only_reap_returns_ok() {
    let file = create_backing_file(BLOCK_SIZE * 16);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

    d.submit_flush().expect("submit_flush");
    d.submit_and_wait(1).expect("submit_and_wait");

    let cmds = reap_ublk_completions(&mut d, 0);
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].result, UBLK_IO_RES_OK);
    assert_eq!(d.flush_ops, 1);
    assert_eq!(d.completed_ops, 1);
    assert_eq!(d.error_ops, 0);
}

// ── 7. Multi-block writes verify counters ────────────────────────────

#[test]
fn multi_block_writes_then_reads_verify_counters() {
    let file = create_backing_file(BLOCK_SIZE * 16);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

    let payload_a: Vec<u8> = vec![0xAA; BLOCK_SIZE];
    let payload_b: Vec<u8> = vec![0xBB; BLOCK_SIZE];
    let mut rbuf_a = vec![0u8; BLOCK_SIZE];
    let mut rbuf_b = vec![0u8; BLOCK_SIZE];

    d.write_at(0, &payload_a).expect("write block 0");
    d.write_at(BLOCK_SIZE as u64 * 2, &payload_b)
        .expect("write block 2");
    d.flush().expect("flush");

    assert_eq!(d.write_ops, 2);
    assert_eq!(d.bytes_written, (BLOCK_SIZE * 2) as u64);

    d.read_at(0, &mut rbuf_a).expect("read block 0");
    assert_eq!(&rbuf_a[..], &payload_a[..]);

    d.read_at(BLOCK_SIZE as u64, &mut rbuf_b)
        .expect("read block 1");
    assert_eq!(&rbuf_b[..], &vec![0u8; BLOCK_SIZE][..]);

    let mut rbuf_c = vec![0u8; BLOCK_SIZE];
    d.read_at(BLOCK_SIZE as u64 * 2, &mut rbuf_c)
        .expect("read block 2");
    assert_eq!(&rbuf_c[..], &payload_b[..]);

    assert_eq!(d.read_ops, 3);
    assert_eq!(d.bytes_read, (BLOCK_SIZE * 3) as u64);
    assert_eq!(d.completed_ops, 6); // 2 writes + 1 flush + 3 reads
    assert_eq!(d.error_ops, 0);
}

// ── 8. Discard and write_zeroes via dispatcher ────────────────────────

#[test]
fn discard_and_write_zeroes_ops_update_counters() {
    let file = create_backing_file(BLOCK_SIZE * 16);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");

    let payload: Vec<u8> = vec![0xCC; BLOCK_SIZE * 4];
    d.write_at(0, &payload).expect("write");
    d.flush().expect("flush");

    // Discard first two blocks
    d.discard_at(0, (BLOCK_SIZE * 2) as u64).expect("discard");
    assert_eq!(d.discard_ops, 1);

    // Write-zeroes on block 2
    d.write_zeroes_at((BLOCK_SIZE * 2) as u64, BLOCK_SIZE as u64)
        .expect("write_zeroes");
    assert_eq!(d.write_zeroes_ops, 1);

    assert_eq!(d.completed_ops, 4); // write + flush + discard + zeroes
    assert_eq!(d.error_ops, 0);

    // Read discarded blocks — should complete without error
    let mut rbuf = vec![0xFFu8; BLOCK_SIZE];
    d.read_at(0, &mut rbuf).expect("read");
    assert_eq!(d.read_ops, 1);
}

// ── 9. dispatch_ublk_io_descriptor error paths ────────────────────────

#[test]
fn dispatch_descriptor_rejects_out_of_range() {
    let file = create_backing_file(BLOCK_SIZE * 4);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");
    let geo = geometry(4);
    let mut buf = vec![0u8; BLOCK_SIZE];

    let result = dispatch_ublk_io_descriptor(&mut d, read_desc(10), geo, Some(&mut buf));
    assert!(result.is_err(), "out-of-range read should fail");
    match result.unwrap_err() {
        UblkIoDispatchError::OutOfRange => {}
        e => panic!("expected OutOfRange, got {e:?}"),
    }
}

#[test]
fn dispatch_descriptor_rejects_unaligned() {
    let file = create_backing_file(BLOCK_SIZE * 4);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");
    let geo = geometry(4);
    let mut buf = vec![0u8; BLOCK_SIZE];

    let desc = io_desc(UBLK_IO_OP_READ, 0, 1, 8, 0x2000_0000);
    let result = dispatch_ublk_io_descriptor(&mut d, desc, geo, Some(&mut buf));
    assert!(result.is_err(), "unaligned read should fail");
    match result.unwrap_err() {
        UblkIoDispatchError::SectorRangeNotBlockAligned => {}
        e => panic!("expected SectorRangeNotBlockAligned, got {e:?}"),
    }
}

#[test]
fn ordinary_flush_shape_direct_counts_only_valid_descriptors() {
    let file = create_backing_file(BLOCK_SIZE);
    let mut ring = UblkIoUringDispatcher::new(file.as_fd()).unwrap();
    let mut results = Vec::new();
    for (start, count, addr) in [
        (0, 0, 0),
        (u64::MAX, 0, 0),
        (0, 0, 4096),
        (u64::MAX, 0, 4096),
        (1, 0, 0),
        (u64::MAX, 1, 4096),
    ] {
        let d = io_desc(UBLK_IO_OP_FLUSH, 0, start, count, addr);
        let result = dispatch_ublk_io_descriptor(&mut ring, d, geometry(1), None);
        results.push((result, ring.flush_ops));
    }
    assert_eq!(
        results,
        [
            (Ok(0), 1),
            (Ok(0), 2),
            (Err(UblkIoDispatchError::UnexpectedBufferAddress), 2),
            (Err(UblkIoDispatchError::UnexpectedBufferAddress), 2),
            (Err(UblkIoDispatchError::RangeOnFlush), 2),
            (Err(UblkIoDispatchError::RangeOnFlush), 2)
        ]
    );
    assert_eq!(
        (ring.read_ops, ring.write_ops, ring.completed_ops),
        (0, 0, 2)
    );
}

#[test]
fn dispatch_descriptor_rejects_flush_with_range() {
    let file = create_backing_file(BLOCK_SIZE * 4);
    let mut d = UblkIoUringDispatcher::new(file.as_fd()).expect("dispatcher");
    let geo = geometry(4);

    let desc = io_desc(UBLK_IO_OP_FLUSH, 0, 8, 0, 0);
    let result = dispatch_ublk_io_descriptor(&mut d, desc, geo, None);
    assert!(result.is_err(), "flush with range should fail");
    match result.unwrap_err() {
        UblkIoDispatchError::RangeOnFlush => {}
        e => panic!("expected RangeOnFlush, got {e:?}"),
    }
}
