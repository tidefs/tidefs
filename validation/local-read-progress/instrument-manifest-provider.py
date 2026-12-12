#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold the host manifest frame on its exact member, in a disposable source copy."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("source", type=Path)
args = parser.parse_args()
path = args.source / "crates/tidefs-local-object-store/src/host_manifest_read.rs"
source = path.read_text()
before = "    for (mut offset, mut left) in ranges {\n"
after = '''    for (index, (mut offset, mut left)) in ranges.into_iter().enumerate() {
        if index == 1 {
            use std::os::fd::AsRawFd;
            let fd_path = format!("/proc/self/fd/{}", member.as_raw_fd());
            let actual = std::fs::read_link(fd_path)?;
            if let (Some(peer), Some(entered)) = (
                std::env::var_os("TIDEFS_TEST_PEER_MEMBER"), std::env::var_os("TIDEFS_TEST_PEER_ENTERED"),
            ) {
                if actual == Path::new(&peer) {
                    std::fs::OpenOptions::new().create_new(true).write(true).open(entered)?;
                }
            }
            if let (Some(member_path), Some(arm), Some(ready), Some(release)) = (
                std::env::var_os("TIDEFS_TEST_STALL_MEMBER"),
                std::env::var_os("TIDEFS_TEST_STALL_ARM"),
                std::env::var_os("TIDEFS_TEST_STALL_READY"),
                std::env::var_os("TIDEFS_TEST_STALL_RELEASE"),
            ) {
                if Path::new(&arm).exists() && actual == Path::new(&member_path) {
                    std::fs::OpenOptions::new().create_new(true).write(true).open(ready)?;
                    let mut byte = [0];
                    File::open(release)?.read_exact(&mut byte)?;
                    match byte {
                        [b'g'] => (),
                        [b'e'] => return Err(rustix::io::Errno::IO.into()),
                        _ => return Err(invalid("fixture release")),
                    }
                }
            }
        }
'''
assert source.count(before) == 1, "unexpected host provider source"
path.write_text(source.replace(before, after))
