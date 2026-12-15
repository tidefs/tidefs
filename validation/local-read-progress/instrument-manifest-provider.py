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

# Drop only status, retaining all passed descriptors and the copy below.
source = path.read_text()
before = "    let result = copy_request(request, files);"
after = """    if matches!(&request[..4], b"TMR1") {
        if let Some(marker) = std::env::var_os("TIDEFS_TEST_LOSE_STATUS") {
            if std::fs::remove_file(marker).is_ok() {
                stream.shutdown(std::net::Shutdown::Write)?;
            }
        }
    }
    let result = copy_request(request, files);"""
assert source.count(before) == 1, "unexpected host custody source"
path.write_text(source.replace(before, after))

path = args.source / "apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs"
source = path.read_text()
before = "            Ok(Some(pending)) => hosted.pending = Some((request, HostedFsyncIo::Manifest(pending))),"
after = """            Ok(Some(pending)) => {
                if std::env::var_os("TIDEFS_TEST_TRACE_MANIFEST_POST").is_some() {
                    eprintln!("QA_MANIFEST_POST {}", request.ino);
                }
                hosted.pending = Some((request, HostedFsyncIo::Manifest(pending)));
            },"""
assert source.count(before) == 1, "unexpected host manifest admission"
path.write_text(source.replace(before, after))

# Observe both sides of the actual adapter call, without changing its deadline.
source = path.read_text()
before = """                if !retiring.drain(Duration::from_secs(2)) {"""
after = """                let trace = std::env::var_os("TIDEFS_TEST_TRACE_MANIFEST_DRAIN").is_some();
                if trace { eprintln!("QA_MANIFEST_DRAIN start"); }
                let drained = retiring.drain(Duration::from_secs(2));
                if trace { eprintln!("QA_MANIFEST_DRAIN finished {drained}"); }
                if !drained {"""
assert source.count(before) == 1, "unexpected host manifest destroy drain"
path.write_text(source.replace(before, after))
