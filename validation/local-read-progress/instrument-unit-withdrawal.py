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
            'read, handle, ino, fh, reply: Some(reply), abort, verified: None,', '''read, handle, ino, fh, reply: Some(reply), abort, verified: None,
                        qa_unique: req.unique(),''')
    slot = '*slot = Some(HostedReadReply {'
    replace(root, adapter + 'fuse_vfs_adapter.rs', slot,
            'eprintln!("QA_UNIT post {} {} {}", req.unique(), ino, fh);\n                    ' + slot)
    # Use the same probes on the original Vec and the checked reply window.
    fuse = adapter + 'fuse_vfs_adapter.rs'
    data = 'bytes.as_slice()' if 'reply.data(bytes.as_slice())' in (root / fuse).read_text() else '&bytes'
    size = 'bytes.as_slice().len()' if data != '&bytes' else 'bytes.len()'
    replace(root, fuse,
            f'''                Ok(bytes) if current => reply.data({data}),
                Ok(_) => reply.reply_errno(Errno::EAGAIN),''',
            f'''                Ok(bytes) if current => {{
                    eprintln!("QA_UNIT reply {{}} current {{}}", pending.qa_unique, {size});
                    eprintln!("QA_DIRECT exact {{}}", pending.ino);
                    reply.data({data});
                }}
                Ok(bytes) => {{
                    eprintln!("QA_UNIT reply {{}} withdrawn {{}}", pending.qa_unique, {size});
                    eprintln!("QA_DIRECT refuse withdrawn {{}}", pending.ino);
                    reply.reply_errno(Errno::EAGAIN);
                }}''')
    replace(root, fs, 'impl DerefMut for SharedPoolOwnerGuard<\'_> {\n    fn deref_mut(&mut self) -> &mut Self::Target {\n        self.open_reads.lock().unwrap().fill(None);',
            '''impl DerefMut for SharedPoolOwnerGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let mut views = self.open_reads.lock().unwrap();
        if views.iter().any(Option::is_some) { eprintln!("QA_UNIT withdraw generic"); }
        views.fill(None);''')
    replace(root, fs, '                views.fill(None);\n            },\n        );',
            '''                for view in views.iter().flatten() {
                    eprintln!("QA_UNIT withdraw reclaim {} {:?}", view.read.record.inode_id.get(), view.bindings);
                }
                views.fill(None);
            },
        );''')
    replace(root, fs, '                        join = Some(writer);\n                        return;',
            '''                        for view in views.iter().flatten() {
                            eprintln!("QA_UNIT join reclaim {} {:?}", view.read.record.inode_id.get(), view.bindings);
                        }
                        join = Some(writer);
                        return;''')
    replace(root, fs, '                before_mutation(IdleReclaimMutation::ProtectedFiles);',
            '''                before_mutation(IdleReclaimMutation::ProtectedFiles);
                if let Some(gate) = std::env::var_os("TIDEFS_QA_UNIT_RECLAIM_RELEASE") {
                    let end = std::time::Instant::now() + Duration::from_secs(2);
                    while !std::path::Path::new(&gate).is_file() {
                        assert!(std::time::Instant::now() < end, "fixture did not release reclaim");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }''')
    replace(root, fuse, '                    pending.verified = Some(bytes);',
            f'''                    eprintln!("QA_UNIT parked {{}} {{}}", pending.qa_unique, {size});
                    pending.verified = Some(bytes);''')
    replace(root, adapter + 'lib.rs',
            '''        std::time::Instant::now() >= self.next_tick
            && self''',
            '''        std::env::var_os("TIDEFS_QA_UNIT_MAINTENANCE").is_none_or(|gate| std::path::Path::new(&gate).is_file())
            && std::time::Instant::now() >= self.next_tick
            && self''')
    replace(root, fs, '        #[cfg(target_os = "linux")]\n        if let Some(writer) = join {',
            '''        if let Ok(ref slice) = result {
            if !slice.preparing {
                eprintln!("QA_UNIT reclaim settled {} {}", slice.entries_drained, slice.checkpoint_bytes);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(writer) = join {''')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
