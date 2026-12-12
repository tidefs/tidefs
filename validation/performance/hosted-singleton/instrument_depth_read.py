#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join diagnostic owner and worker spans by the live output memfd inode."""

import argparse
from pathlib import Path

from instrument_dispatch_spans import patch


def main(root):
    host = 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
    patch(root, host, [
        ('''    let len = kind.checked_len(ranges)?;
    let stream = connect_lane(directory, READ_LANE)?;''', '''    let started = qa_read_clock();
    let len = kind.checked_len(ranges)?;
    let stream = connect_lane(directory, READ_LANE)?;
    let connected = qa_read_clock();'''),
        ('''    if send_request(&stream, &request, [member.as_fd(), import_fence.as_fd(), output.as_fd()])? != request.len() {''', '''    let key = output.metadata()?.ino();
    let sending = qa_read_clock();
    if send_request(&stream, &request, [member.as_fd(), import_fence.as_fd(), output.as_fd()])? != request.len() {'''),
        ('''    Ok(PendingReadFrames { status: HostStatus::new(stream), output, len })''', '''    if matches!(kind, FrameReadKind::FirstUnit) {
        QA_READ_POST.with(|post| post.set(Some((key, started, connected, sending, qa_read_clock()))));
    }
    Ok(PendingReadFrames { status: HostStatus::new(stream), output, len })'''),
        ('''fn serve_request(stream: &mut UnixStream) -> io::Result<()> {''', '''type QaReadPost = (u64, u128, u128, u128, u128);
thread_local! {
    static QA_READ_POST: std::cell::Cell<Option<QaReadPost>> = const { std::cell::Cell::new(None) };
    static QA_READ_WORK: std::cell::Cell<Option<(u64, u128, u128, u128)>> = const { std::cell::Cell::new(None) };
}

/// Private diagnostic clock shared across the two Linux processes. Only
/// compare ordered samples; the analyzer fails on a backward clock step.
pub fn qa_read_clock() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}

/// Take the one first-unit handoff on this Pool dispatch thread.
pub fn qa_read_post() -> Option<QaReadPost> {
    QA_READ_POST.with(std::cell::Cell::take)
}

fn serve_request(stream: &mut UnixStream) -> io::Result<()> {'''),
        ('''    let (request, [member, _fence, output]) = receive_request::<REQUEST_BYTES>(stream)?;''', '''    let (request, [member, _fence, output]) = receive_request::<REQUEST_BYTES>(stream)?;
    let received = qa_read_clock();'''),
        ('''    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))
}''', '''    let started = qa_read_clock();
    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))?;
    let sealed = qa_read_clock();
    if matches!(kind, FrameReadKind::FirstUnit) {
        let key = output.metadata()?.ino();
        QA_READ_WORK.with(|work| work.set(Some((key, received, started, sealed))));
    }
    Ok(())
}'''),
        ('''                    let _ = stream.write_all(&status.to_le_bytes());''', '''                    let terminal = qa_read_clock();
                    let sent = stream.write_all(&status.to_le_bytes());
                    if let Some((key, received, started, sealed)) = QA_READ_WORK.with(std::cell::Cell::take) {
                        if sent.is_ok() && status == 0 {
                            eprintln!("QA_DIRECT depth_worker {key} {received} {started} {sealed} {terminal}");
                        }
                    }'''),
    ])
    fs = 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs'
    patch(root, fs, [
        ('''struct HostedReadReply {''', '''struct HostedReadReply {
    qa_read: Option<(u64, u64, u128, u128, u128, u128, u128)>,'''),
        ('''            match self.post_hosted_read(ino, fh, offset, size, lock_owner) {''', '''            use tidefs_local_object_store::host_manifest_read::{qa_read_clock, qa_read_post};
            let entered = qa_read_clock();
            match self.post_hosted_read(ino, fh, offset, size, lock_owner) {'''),
        ('''                        read, handle, ino, fh, reply: Some(reply), abort, verified: None,''', '''                        qa_read: qa_read_post().map(|(key, wire, connected, sending, sent)|
                            (req.unique(), key, entered, wire, connected, sending, sent)),
                        read, handle, ino, fh, reply: Some(reply), abort, verified: None,'''),
        ('''        let result = match pending.verified.take() {
            Some(bytes) => Ok(bytes),
            None => match pending.read.poll() {''', '''        use tidefs_local_object_store::host_manifest_read::qa_read_clock;
        let collection = qa_read_clock();
        let result = match pending.verified.take() {
            Some(bytes) => Ok(bytes),
            None => match pending.read.poll() {'''),
        ('''        let (current, result) = match result {
            Ok(bytes) => {''', '''        let checked = qa_read_clock();
        let (current, result) = match result {
            Ok(bytes) => {'''),
        ('''                Ok(bytes) if current => reply.data(bytes.as_slice()),''', '''                Ok(bytes) if current => {
                    let replying = qa_read_clock();
                    reply.data(bytes.as_slice());
                    let replied = qa_read_clock();
                    if let Some((id, key, entered, wire, connected, sending, sent)) = pending.qa_read {
                        eprintln!("QA_DIRECT depth_owner {key} {id} {entered} {wire} {connected} {sending} {sent} {collection} {checked} {replying} {replied}");
                    }
                }'''),
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
