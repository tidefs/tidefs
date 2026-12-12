#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold checked first-unit transfers at a real shared worker in disposable QA."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
root = parser.parse_args().source
path = root / 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
old = '    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))\n}'
new = '''    if matches!(kind, FrameReadKind::FirstUnit) {
        if let Some(gate) = std::env::var_os("TIDEFS_QA_CROSS_POOL_GATE") {
            let gate = Path::new(&gate);
            let key = format!("{}-{}", member.metadata()?.ino(), ranges[1].0);
            let thread = std::fs::read_link("/proc/thread-self")?;
            eprintln!("QA_CROSS hold {key} {}", thread.display());
            let release = gate.join(&key);
            let limit = if std::env::var_os("TIDEFS_QA_CROSS_POOL_EXTENDED_HOLD").is_some() {
                Duration::from_secs(5)
            } else {
                FRAME_TIMEOUT
            };
            let deadline = std::time::Instant::now() + limit;
            while !release.is_file() {
                if std::time::Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))?;
            eprintln!("QA_CROSS sealed {key} {}", thread.display());
            return Ok(());
        }
    }
    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))
}'''
s = path.read_text()
assert s.count(old) == 1
path.write_text(s.replace(old, new))

path = root / 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs'
old = """            if matches!(pending.read.poll_retired(), Ok(false)) {
                lane.pending[slot] = Some(pending);
            }
            return;"""
new = """            match pending.read.poll_retired() {
                Ok(false) => lane.pending[slot] = Some(pending),
                Ok(true) => eprintln!("QA_CROSS retired {}", pending.ino),
                Err(_) => (),
            }
            return;"""
s = path.read_text()
assert s.count(old) == 1
path.write_text(s.replace(old, new))
