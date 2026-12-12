#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute request-view outcomes in a disposable diagnostic build."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
root = parser.parse_args().source


def patch(path, edits):
    p = root / path
    text = p.read_text()
    for before, after in edits:
        assert text.count(before) == 1, before
        text = text.replace(before, after)
    p.write_text(text)


patch('crates/tidefs-local-filesystem/src/lib.rs', [
    ('''        let owner = self.try_borrow_checked().map_err(|error| if error == Errno::EBUSY { Errno::EAGAIN } else { error })?;
        let Some(record) = Self::clean_open_read_record''', '''        let owner = self.try_borrow_checked().map_err(|error| {
            if error == Errno::EBUSY {
                eprintln!("QA_DIRECT refuse owner-busy {}", inode.get());
                Errno::EAGAIN
            } else { error }
        })?;
        let Some(record) = Self::clean_open_read_record'''),
    ('''        let slot = self.open_read_slots().find(|&slot| views[slot].is_none()).ok_or(Errno::EAGAIN)?;
        let Some(reader) = source.pin() else { return Err(Errno::EAGAIN); };''', '''        let Some(slot) = self.open_read_slots().find(|&slot| views[slot].is_none()) else {
            eprintln!("QA_DIRECT refuse registered-full {}", inode.get());
            return Err(Errno::EAGAIN);
        };
        let Some(reader) = source.pin() else {
            eprintln!("QA_DIRECT refuse pin {}", inode.get());
            return Err(Errno::EAGAIN);
        };'''),
])
patch('apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs', [
    ('''            return if lane.width == 2 { Err(Errno::EAGAIN) } else { Ok(None) };
        }
        let read = lane.owner.post_open_file_read''', '''            return if lane.width == 2 {
                eprintln!("QA_DIRECT refuse pending-full {ino}");
                Err(Errno::EAGAIN)
            } else { Ok(None) };
        }
        let read = lane.owner.post_open_file_read'''),
    ('''                Ok(bytes) if current => reply.data(&bytes),
                Ok(_) => reply.reply_errno(Errno::EAGAIN),''', '''                Ok(bytes) if current => {
                    reply.data(&bytes);
                    eprintln!("QA_DIRECT exact {}", pending.ino);
                }
                Ok(_) => {
                    eprintln!("QA_DIRECT refuse withdrawn {}", pending.ino);
                    reply.reply_errno(Errno::EAGAIN);
                }'''),
    ('''        if let Some(abort) = req.abort_handle() {
            match self.post_hosted_read''', '''        let mut qa_eligible = false;
        if let Some(abort) = req.abort_handle() {
            qa_eligible = self.hosted_read.is_some();
            match self.post_hosted_read'''),
    ('''        match self.dispatch_read(&ctx, ino, fh, offset, size, lock_owner) {''', '''        #[cfg(target_os = "linux")]
        if qa_eligible { eprintln!("QA_DIRECT native {ino}"); }
        match self.dispatch_read(&ctx, ino, fh, offset, size, lock_owner) {'''),
])
patch('crates/tidefs-local-object-store/src/host_manifest_read.rs', [
    ('''    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))
}''', '''    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))?;
    if matches!(kind, FrameReadKind::FirstUnit) {
        eprintln!("QA_DIRECT sealed {}", ranges[1].0);
    }
    Ok(())
}'''),
])
