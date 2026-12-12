#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Label published-read admission and withdrawal on disposable media."""

import argparse
from pathlib import Path


def patch(root, path, pairs):
    p = root / path
    text = p.read_text()
    for before, after in pairs:
        assert text.count(before) == 1, (path, before)
        text = text.replace(before, after)
    p.write_text(text)


def main(root):
    patch(root, 'crates/tidefs-local-filesystem/src/lib.rs', [
        ('''        self.open_reads.lock().unwrap().fill(None);
        &mut self.owner''', '''        let mut views = self.open_reads.lock().unwrap();
        let count = views[OPEN_READ_VIEWS..].iter().flatten().count();
        if count != 0 { eprintln!("QA_DIRECT withdraw generic {count}"); }
        views.fill(None);
        &mut self.owner'''),
        ('''                views.fill(None);
            },
        );''', '''                let count = views[OPEN_READ_VIEWS..].iter().flatten().count();
                let kind = match _kind {
                    IdleReclaimMutation::VolumeRelease => "volume",
                    IdleReclaimMutation::Checkpoint => "checkpoint",
                    IdleReclaimMutation::ProtectedFiles => "protected",
                };
                eprintln!("QA_DIRECT withdraw maintenance-{kind} {count}");
                views.fill(None);
            },
        );'''),
        ('''        for slot in views.iter_mut() {
            let Some(view) = slot else { continue; };
            if view.reclaim_join.is_none()''', '''        let mut lost = 0;
        let mut restored = 0;
        for slot in views.iter_mut() {
            let Some(view) = slot else { continue; };
            if view.reclaim_join.is_none()'''),
        ('''                view.source = source.clone();
                view.reclaim_join = None;
            } else {
                *slot = None;
            }
        }''', '''                view.source = source.clone();
                view.reclaim_join = None;
                restored += 1;
            } else {
                *slot = None;
                lost += 1;
            }
        }
        eprintln!("QA_DIRECT join-finished {success} {} {restored} {lost}", source.is_some());'''),
        ('''        let Ok(Some(record)) = Self::clean_open_read_record(&owner, inode) else { return; };''', '''        let Ok(Some(record)) = Self::clean_open_read_record(&owner, inode) else {
            if descriptor { eprintln!("QA_DIRECT open refused-record {} {handle}", inode.get()); }
            return;
        };'''),
        ('''        if descriptor && !record.xattrs.is_empty() { return; }
        let Ok(Some(source)) = owner.store.pool().detached_member_source() else { return; };''', '''        if descriptor && !record.xattrs.is_empty() { return; }
        let Ok(Some(source)) = owner.store.pool().detached_member_source() else {
            if descriptor { eprintln!("QA_DIRECT open refused-source {} {handle}", inode.get()); }
            return;
        };
        if descriptor { eprintln!("QA_DIRECT open published {} {handle}", inode.get()); }'''),
        ('''        }) else { return Err(Errno::EAGAIN); };
        let Some(source) = view.source.clone() else { return Err(Errno::EAGAIN); };''', '''        }) else {
            eprintln!("QA_DIRECT refuse missing-binding {} {}", inode.get(), binding.0);
            return Err(Errno::EAGAIN);
        };
        let Some(source) = view.source.clone() else {
            eprintln!("QA_DIRECT refuse parked {} {}", inode.get(), binding.0);
            return Err(Errno::EAGAIN);
        };'''),
        ('''        let slot = self.primary_request_slots().find(|&slot| views[slot].is_none()).ok_or(Errno::EAGAIN)?;
        let Some(reader) = source.pin() else { return Err(Errno::EAGAIN); };''', '''        let Some(slot) = self.primary_request_slots().find(|&slot| views[slot].is_none()) else {
            eprintln!("QA_DIRECT refuse registered-full {}", record.inode_id.get());
            return Err(Errno::EAGAIN);
        };
        let Some(reader) = source.pin() else {
            eprintln!("QA_DIRECT refuse pin {}", record.inode_id.get());
            return Err(Errno::EAGAIN);
        };'''),
    ])
    patch(root, 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs', [
        ('''                Ok(bytes) if current => reply.data(bytes.as_slice()),
                Ok(_) => reply.reply_errno(Errno::EAGAIN),''', '''                Ok(bytes) if current => {
                    eprintln!("QA_DIRECT exact {}", pending.ino);
                    reply.data(bytes.as_slice());
                }
                Ok(_) => {
                    eprintln!("QA_DIRECT refuse withdrawn {}", pending.ino);
                    reply.reply_errno(Errno::EAGAIN);
                }'''),
        ('''            return if lane.width == 2 { Err(Errno::EAGAIN) } else { Ok(None) };
        }
        let read = lane.owner.post_open_file_read''', '''            eprintln!("QA_DIRECT refuse pending-full {ino}");
            return if lane.width == 2 { Err(Errno::EAGAIN) } else { Ok(None) };
        }
        let read = lane.owner.post_open_file_read'''),
    ])
    patch(root, 'crates/tidefs-local-object-store/src/host_manifest_read.rs', [
        ('''    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))
}''', '''    copy_frames(&member, &output, ranges.into_iter().chain(kind.unit_tail(ranges)?))?;
    if matches!(kind, FrameReadKind::FirstUnit) {
        eprintln!("QA_DIRECT sealed {}", ranges[1].0);
    }
    Ok(())
}'''),
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
