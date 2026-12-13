#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Instrument the write worker at the first transfer into the fixture's exact member."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
args = parser.parse_args()
path = args.source / 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
source = path.read_text()
before = '        if splice(&pipe_in, None, &member, Some(&mut offset), count, SpliceFlags::empty())? != count {\n'
after = '''        if from == count as u64 {
            use std::os::fd::AsRawFd;
            let device = std::fs::read_link(format!("/proc/self/fd/{}", member.as_raw_fd()))?;
            let mark = |key| std::env::var_os(key).map(std::path::PathBuf::from);
            let hold_offset = std::env::var("QA_APPEND_OFFSET").ok();
            if mark("QA_APPEND_A").as_ref() == Some(&device)
                && hold_offset.as_ref().is_none_or(|value| *value == offset.to_string())
            {
                std::fs::write(mark("QA_APPEND_HELD").expect("held marker"), offset.to_string())?;
                File::open(mark("QA_APPEND_RELEASE").expect("release gate"))?.read_exact(&mut [0])?;
            } else if mark("QA_APPEND_B").as_ref() == Some(&device) {
                std::fs::write(mark("QA_APPEND_PEER").expect("peer marker"), offset.to_string())?;
            }
        }
'''
assert source.count(before) == 1, 'unexpected host write transport'
path.write_text(source.replace(before, after + before))
