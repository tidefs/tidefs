#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Instrument a throwaway build; close status before the first held read."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
root = parser.parse_args().source


def replace(path, before, after):
    p = root / path
    text = p.read_text()
    assert text.count(before) == 1, (path, before)
    p.write_text(text.replace(before, after))


worker = 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
replace(worker, '    let result = copy_request(request, files);', '''    if std::env::var_os("TIDEFS_QA_LOSE_FIRST_READ_STATUS").is_some() {
        static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        if FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
            stream.shutdown(std::net::Shutdown::Write)?;
            eprintln!("QA_CUSTODY status-lost");
        }
    }
    let result = copy_request(request, files);''')
replace(worker, '    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_ranges(ranges)?.into_iter().flatten()))', '''    if let Some(gate) = std::env::var_os("TIDEFS_QA_CROSS_POOL_GATE") {
        let key = format!("{}-{}", member.metadata()?.ino(), ranges[1].0);
        let thread = std::fs::read_link("/proc/thread-self")?;
        let release = Path::new(&gate).join(&key);
        eprintln!("QA_CROSS hold {key} {}", thread.display());
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while !release.is_file() {
            if std::time::Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_ranges(ranges)?.into_iter().flatten()))?;
        eprintln!("QA_CROSS sealed {key} {}", thread.display());
        return Ok(());
    }
    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_ranges(ranges)?.into_iter().flatten()))''')
adapter = 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs'
replace(adapter, '''            // Reply timeout does not retire the generation pin. Reap the
            // same bounded slot when the peer finishes, without touching bytes.
            if matches!(pending.read.poll_retired(), Ok(false)) {
                lane.pending[slot] = Some(pending);
            }''', '''            match pending.read.poll_retired() {
                Ok(false) => lane.pending[slot] = Some(pending),
                Ok(true) => eprintln!("QA_CROSS retired {}", pending.ino),
                Err(_) => (),
            }''')
replace(adapter, '        Ok(read.map(|read| (handle, read)))', '''        if read.is_some() && std::env::var_os("TIDEFS_QA_CROSS_OWNER").is_some() {
            eprintln!("QA_UNIT post {ino}-{fh}");
        }
        Ok(read.map(|read| (handle, read)))''')
replace('apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs',
        '''        std::time::Instant::now() >= self.next_tick
            && self''',
        '''        std::env::var_os("TIDEFS_QA_UNIT_MAINTENANCE")
            .is_none_or(|gate| std::path::Path::new(&gate).is_file())
            && std::time::Instant::now() >= self.next_tick
            && self''')

replace(adapter, '''        } else if current {
            reply.data(bytes.as_slice());''', '''        } else if current {
            if std::env::var_os("TIDEFS_QA_CROSS_OWNER").is_some() {
                eprintln!("QA_UNIT reply {}-{} current {}", pending.ino, pending.fh, bytes.as_slice().len());
            }
            reply.data(bytes.as_slice());''')
