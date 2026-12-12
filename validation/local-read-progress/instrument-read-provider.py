#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold one exact file-frame request in a disposable host reader build."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
args = parser.parse_args()
path = args.source / 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
source = path.read_text()
before = '    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))\n'
after = '''    if matches!(kind, FrameReadKind::File | FrameReadKind::FirstUnit) {
        use std::os::fd::AsRawFd;
        let path = std::fs::read_link(format!("/proc/self/fd/{}", member.as_raw_fd()))?;
        if std::env::var_os("QA_READ_UNIT").is_some()
            && !matches!(kind, FrameReadKind::FirstUnit) {
            return Err(invalid("fixture did not send the first-unit protocol"));
        }
        let marker = |key| std::env::var_os(key).map(std::path::PathBuf::from);
        if marker("QA_READ_MEMBER").as_ref() == Some(&path) {
            if let Some(second) = marker("QA_READ_SECOND") {
                let held = marker("QA_READ_HELD").expect("held marker");
                // The fixture only issues B after A writes its exact offset.
                if held.is_file() && std::fs::read_to_string(&held)? != ranges[1].0.to_string() {
                    std::fs::write(second, ranges[1].0.to_string())?;
                    if let Some(gate) = marker("QA_READ_SECOND_GATE") {
                        File::open(gate)?.read_exact(&mut [0])?;
                    }
                    return copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?));
                }
            }
            eprintln!("QA read frame lengths {:?}; tail {:?}", ranges.map(|(_, n)| n), kind.unit_tail(ranges)?.map(|(_, n)| n));
            std::fs::write(marker("QA_READ_HELD").expect("held marker"), ranges[1].0.to_string())?;
            File::open(marker("QA_READ_RELEASE").expect("release gate"))?.read_exact(&mut [0])?;
            if let Some(drained) = marker("QA_READ_RELEASED") { File::create(drained)?; }
        } else if marker("QA_READ_PEER_MEMBER").as_ref() == Some(&path) {
            File::create(marker("QA_READ_PEER").expect("peer marker"))?;
        }
    }
'''
assert source.count(before) == 1, 'unexpected host read transport'
path.write_text(source.replace(before, after + before))
