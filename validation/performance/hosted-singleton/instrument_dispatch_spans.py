#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Add timing markers to a disposable published-view build only."""

import argparse
from pathlib import Path


def patch(root, path, pairs):
    p = root / path
    original = p.read_text()
    for before, after in pairs:
        assert original.count(before) == 1, (path, before)
        original = original.replace(before, after)
    p.write_text(original)


def main(root):
    patch(root, 'crates/tidefs-local-filesystem/src/content.rs', [
        ('''        let Some(bytes) = reader.read_metadata(key)? else {
            return Ok(None);
        };
        let Some(manifest) = decode_detached_manifest_window''',
         '''        let started = std::time::Instant::now();
        let Some(bytes) = reader.read_metadata(key)? else {
            return Ok(None);
        };
        let metadata = started.elapsed();
        let Some(manifest) = decode_detached_manifest_window'''),
        ('''                let mut plan = Self::prepare_window(manifest, keyspace, inode_id, offset, clipped, |keys| reader.prepare(keys))?;
                if let Some(plan) = &mut plan { plan.first_unit = Some(units); }''',
         '''                let selected = std::time::Instant::now();
                let mut plan = Self::prepare_window(manifest, keyspace, inode_id, offset, clipped, |keys| reader.prepare(keys))?;
                if let Some(plan) = &mut plan {
                    plan.first_unit = Some(units);
                    eprintln!("QA_DIRECT prepare {} {} {} {}", inode_id.get(), metadata.as_nanos(),
                        selected.duration_since(started).saturating_sub(metadata).as_nanos(), selected.elapsed().as_nanos());
                }'''),
    ])
    patch(root, 'crates/tidefs-local-filesystem/src/lib.rs', [
        ('''        let Some(pending) = plan.post_single_chunk(directory, fence).map_err(map)? else { return Ok(None); };''',
         '''        let started = std::time::Instant::now();
        let Some(pending) = plan.post_single_chunk(directory, fence).map_err(map)? else { return Ok(None); };
        eprintln!("QA_DIRECT submit {} {}", inode.get(), started.elapsed().as_nanos());'''),
    ])
    adapter = 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs'
    patch(root, adapter, [
        ('''struct HostedReadReply {''', '''struct HostedReadReply {
    qa_posted: std::time::Instant,'''),
        ('''                        read, handle, ino, fh, reply: Some(reply), abort, verified: None,''',
         '''                        qa_posted: std::time::Instant::now(),
                        read, handle, ino, fh, reply: Some(reply), abort, verified: None,'''),
        ('''        let result = match pending.verified.take() {
            Some(bytes) => Ok(bytes),
            None => match pending.read.poll() {''',
         '''        let poll_started = std::time::Instant::now();
        let first = pending.verified.is_none();
        let result = match pending.verified.take() {
            Some(bytes) => Ok(bytes),
            None => match pending.read.poll() {'''),
        ('''        let (current, result) = match result {
            Ok(bytes) => {''',
         '''        let polled = std::time::Instant::now();
        if first && result.is_ok() {
            eprintln!("QA_DIRECT ready {} {} {}", pending.ino,
                poll_started.duration_since(pending.qa_posted).as_nanos(), polled.duration_since(poll_started).as_nanos());
        }
        let (current, result) = match result {
            Ok(bytes) => {'''),
    ])

    patch(root, 'crates/tidefs-local-object-store/src/host_manifest_read.rs', [
        ('''    let stream = connect_lane(directory, READ_LANE)?;
    let output: File = memfd_create("tidefs-read-output", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();''',
         '''    let started = std::time::Instant::now();
    let (stream, setup) = connect_read_lane_measured(directory)?;
    let connected = std::time::Instant::now();
    let output: File = memfd_create("tidefs-read-output", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();
    let allocated = std::time::Instant::now();'''),
        ('''    if send_request(&stream, &request, [member.as_fd(), import_fence.as_fd(), output.as_fd()])? != request.len() {
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }
    Ok(PendingReadFrames''',
         '''    if send_request(&stream, &request, [member.as_fd(), import_fence.as_fd(), output.as_fd()])? != request.len() {
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }
    let sent = std::time::Instant::now();
    if matches!(kind, FrameReadKind::FirstUnit) {
        eprintln!("QA_DIRECT post_wire {} {} {} {} {} {} {}", ranges[1].0,
            setup[0], setup[1], setup[2], allocated.duration_since(connected).as_nanos(),
            sent.duration_since(allocated).as_nanos(), sent.duration_since(started).as_nanos());
    }
    Ok(PendingReadFrames'''),
        ('''fn connect_lane(directory: &Path, lane: &str) -> io::Result<UnixStream> {''',
         '''fn connect_read_lane_measured(directory: &Path) -> io::Result<(UnixStream, [u128; 3])> {
    let start = std::time::Instant::now();
    let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
    let made = std::time::Instant::now();
    connect(&fd, &SocketAddrUnix::new(directory.join(READ_LANE))?)?;
    let joined = std::time::Instant::now();
    let stream = UnixStream::from(fd);
    root_peer(&stream)?;
    Ok((stream, [made.duration_since(start).as_nanos(), joined.duration_since(made).as_nanos(), joined.elapsed().as_nanos()]))
}

fn connect_lane(directory: &Path, lane: &str) -> io::Result<UnixStream> {'''),
        ('''    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))
}''',
         '''    let started = std::time::Instant::now();
    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))?;
    let elapsed = started.elapsed();
    if matches!(kind, FrameReadKind::FirstUnit) {
        eprintln!("QA_DIRECT sealed {}", ranges[1].0);
        eprintln!("QA_DIRECT worker_copy {} {}", ranges[1].0, elapsed.as_nanos());
    }
    Ok(())
}'''),
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
