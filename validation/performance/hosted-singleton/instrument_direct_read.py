#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Insert phase markers in a disposable copy of the direct-read prototype."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
root = parser.parse_args().source


def insert(path, function, edits):
    path = root / path
    original = path.read_text()
    start = original.index(function)
    source = original[start:]
    for old, new in edits:
        location = source.index(old)
        source = source[:location] + new + source[location + len(old):]
    path.write_text(original[:start] + source)


adapter = 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs'
fs = 'crates/tidefs-local-filesystem/src/'
store = 'crates/tidefs-local-object-store/src/'
insert(adapter, 'struct HostedReadReply {', [
    ('    deadline:', '    admitted: std::time::Instant,\n    posted: std::time::Instant,\n    deadline:'),
])
insert(adapter, '    fn complete_hosted_read(', [
    ('        let result = match pending.read.poll()',
     '        let collecting = std::time::Instant::now();\n        let result = match pending.read.poll()'),
    ('        let current = lane.owner.open_file_read_is_current',
     '        let decoded = std::time::Instant::now();\n        let current = lane.owner.open_file_read_is_current'),
    ('Ok(bytes) if current => reply.data(&bytes),', '''Ok(bytes) if current => {
                    let replying = std::time::Instant::now();
                    reply.data(&bytes);
                    eprintln!("QA_DIRECT hosted {} {} {} {} {}", (pending.posted - pending.admitted).as_nanos(),
                        (collecting - pending.posted).as_nanos(), (decoded - collecting).as_nanos(),
                        (replying - decoded).as_nanos(), replying.elapsed().as_nanos());
                },'''),
])
insert(adapter, '    fn read(\n        &mut self,\n        req:', [
    ('        if let Err(errno) = self.admit_fuse_request(FuseAdmissionOp::Read)',
     '        let admitted = std::time::Instant::now();\n        if let Err(errno) = self.admit_fuse_request(FuseAdmissionOp::Read)'),
    ('read, handle, ino, fh, reply: Some(reply), abort,',
     'read, handle, ino, fh, reply: Some(reply), abort, admitted, posted: std::time::Instant::now(),'),
    ('            Ok(data) => reply.data(&data),', '''            Ok(data) => {
                let replying = std::time::Instant::now();
                reply.data(&data);
                eprintln!("QA_DIRECT native {} {}", (replying - admitted).as_nanos(), replying.elapsed().as_nanos());
            },'''),
])
insert(fs + 'lib.rs', '    pub fn post_open_file_read(', [
    ('        let Some((view, plan))', '        let start = std::time::Instant::now();\n        let Some((view, plan))'),
    ('        let Some(pending) = plan.post_single_chunk',
     '        let selected = std::time::Instant::now();\n        let Some(pending) = plan.post_single_chunk'),
    ('        Ok(Some(PendingOpenFileRead',
     '        eprintln!("QA_DIRECT select {} {}", (selected - start).as_nanos(), selected.elapsed().as_nanos());\n        Ok(Some(PendingOpenFileRead'),
])
insert(fs + 'content.rs', 'impl PendingChunkRead {', [
    ('        MemberReadPlan::decode_window', '        let start = std::time::Instant::now();\n        let result = MemberReadPlan::decode_window'),
    ('            .map(Some)\n    }',
     '            .map(Some);\n        eprintln!("QA_DIRECT decode {}", start.elapsed().as_nanos());\n        result\n    }'),
])
insert(store + 'pool/mod.rs', 'impl PendingMemberFileRead {', [
    ('        let plan = &self.plan.plans[0];', '        let verifying = std::time::Instant::now();\n        let plan = &self.plan.plans[0];'),
    ('        let payload = self.plan.accounting.observe',
     '        let receipted = std::time::Instant::now();\n        let payload = self.plan.accounting.observe'),
    ('        verify_detached_payload(payload, expected)?;',
     '        let raw_checked = std::time::Instant::now();\n        verify_detached_payload(payload, expected)?;\n        let body_checked = std::time::Instant::now();'),
    ('        Ok(Some(frames))', '''        eprintln!("QA_DIRECT verify {} {} {} {}", (receipted - verifying).as_nanos(),
            (raw_checked - receipted).as_nanos(), (body_checked - raw_checked).as_nanos(), body_checked.elapsed().as_nanos());
        Ok(Some(frames))'''),
])
insert(store + 'host_manifest_read.rs', 'impl PendingReadFrames {', [
    ('        if !fcntl_get_seals(&self.output)', '        let ready = std::time::Instant::now();\n        if !fcntl_get_seals(&self.output)'),
    ('        let mut frames = vec!', '        let checked = std::time::Instant::now();\n        let mut frames = vec!'),
    ('        Ok(Some(frames))',
     '        eprintln!("QA_DIRECT output {} {}", (checked - ready).as_nanos(), checked.elapsed().as_nanos());\n        Ok(Some(frames))'),
])
insert(store + 'host_manifest_read.rs', 'fn serve_request(', [
    ('    let (request,', '    let start = std::time::Instant::now();\n    let (request,'),
    ('    copy_frames(&member, &output, ranges)', '''    let received = std::time::Instant::now();
    let result = copy_frames(&member, &output, ranges);
    if matches!(kind, FrameReadKind::File) {
        eprintln!("QA_DIRECT worker {} {}", (received - start).as_nanos(), received.elapsed().as_nanos());
    }
    result'''),
])
