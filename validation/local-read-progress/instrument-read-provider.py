#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold one exact file-frame request in a disposable host reader build."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
parser.add_argument('--detached', action='store_true')
args = parser.parse_args()
path = args.source / 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
source = path.read_text()
before = '    copy_frames(&member, &output, ranges)\n'
after = '''    if matches!(kind, FrameReadKind::File) {
        use std::os::fd::AsRawFd;
        let path = std::fs::read_link(format!("/proc/self/fd/{}", member.as_raw_fd()))?;
        let marker = |key| std::env::var_os(key).map(std::path::PathBuf::from);
        let hold_at = std::env::var("QA_READ_OFFSET").ok().map(|value| value.parse::<u64>().expect("read offset"));
        let same_member = marker("QA_READ_MEMBER").as_ref() == Some(&path);
        if same_member && hold_at.is_none_or(|offset| offset == ranges[1].0) {
            std::fs::write(marker("QA_READ_HELD").expect("held marker"), ranges[1].0.to_string())?;
            File::open(marker("QA_READ_RELEASE").expect("release gate"))?.read_exact(&mut [0])?;
            if let Some(drained) = marker("QA_READ_RELEASED") { File::create(drained)?; }
        } else if same_member || marker("QA_READ_PEER_MEMBER").as_ref() == Some(&path) {
            File::create(marker("QA_READ_PEER").expect("peer marker"))?;
        }
    }
'''
if args.detached:
    after = after.replace('FrameReadKind::File)', 'FrameReadKind::Detached)')
assert source.count(before) == 1, 'unexpected host read transport'
path.write_text(source.replace(before, after + before))
