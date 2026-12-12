#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Label exact hosted replies and view withdrawals in a disposable build."""

import argparse
from pathlib import Path


def replace(root, relative, old, new):
    path = root / relative
    source = path.read_text()
    assert source.count(old) == 1, (relative, old)
    path.write_text(source.replace(old, new, 1))


def main(root):
    adapter = 'apps/tidefs-posix-filesystem-adapter-daemon/src/'
    fs = 'crates/tidefs-local-filesystem/src/lib.rs'
    replace(root, adapter + 'fuse_vfs_adapter.rs', 'struct HostedReadReply {',
            'struct HostedReadReply {\n    qa_unique: u64,')
    replace(root, adapter + 'fuse_vfs_adapter.rs',
            'read, handle, ino, fh, reply: Some(reply), abort,', '''read, handle, ino, fh, reply: Some(reply), abort,
                        qa_unique: req.unique(),''')
    replace(root, adapter + 'fuse_vfs_adapter.rs',
            'self.hosted_read.as_mut().unwrap().pending = Some(HostedReadReply {',
            '''eprintln!("QA_UNIT post {} {} {}", req.unique(), ino, fh);
                    self.hosted_read.as_mut().unwrap().pending = Some(HostedReadReply {''')
    replace(root, adapter + 'fuse_vfs_adapter.rs',
            '''                Ok(bytes) if current => reply.data(&bytes),
                Ok(_) => reply.reply_errno(Errno::EAGAIN),''',
            '''                Ok(bytes) if current => {
                    eprintln!("QA_UNIT reply {} current {}", pending.qa_unique, bytes.len());
                    reply.data(&bytes);
                }
                Ok(bytes) => {
                    eprintln!("QA_UNIT reply {} withdrawn {}", pending.qa_unique, bytes.len());
                    reply.reply_errno(Errno::EAGAIN);
                }''')
    replace(root, fs, 'impl DerefMut for SharedPoolOwnerGuard<\'_> {\n    fn deref_mut(&mut self) -> &mut Self::Target {\n        self.open_reads.lock().unwrap().fill(None);',
            '''impl DerefMut for SharedPoolOwnerGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let mut views = self.open_reads.lock().unwrap();
        if views.iter().any(Option::is_some) { eprintln!("QA_UNIT withdraw generic"); }
        views.fill(None);''')
    replace(root, fs,
            '|| { open_reads.lock().unwrap().fill(None); },\n        )\n    }',
            '''|| {
                let mut views = open_reads.lock().unwrap();
                for view in views.iter().flatten() {
                    eprintln!("QA_UNIT withdraw reclaim {} {:?}", view.read.record.inode_id.get(), view.bindings);
                }
                views.fill(None);
            },
        )
    }''')
    replace(root, adapter + 'lib.rs',
            '''        std::time::Instant::now() >= self.next_tick
            && self''',
            '''        std::env::var_os("TIDEFS_QA_UNIT_MAINTENANCE").is_none_or(|gate| std::path::Path::new(&gate).is_file())
            && std::time::Instant::now() >= self.next_tick
            && self''')
    replace(root, adapter + 'lib.rs', '        let drained = slice.entries_drained as u64;',
            '''        let drained = slice.entries_drained as u64;
        if !slice.preparing {
            eprintln!("QA_UNIT reclaim settled {} {}", drained, slice.checkpoint_bytes);
        }''')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
