#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Instrument standalone checkpoint probes in a disposable source copy."""
from pathlib import Path
import sys


def insert(path, target, hook):
    text = path.read_text()
    assert text.count(target) == 1 and 'TIDEFS_QA_LEAF_WAKE' not in text, path
    path.write_text(text.replace(target, hook + target))


source = Path(sys.argv[1])
mode = sys.argv[2] if len(sys.argv) > 2 else 'edit'
if mode == 'foreground-transfer':
    path = source / 'apps/tidefsctl/src/commands/block.rs'
    text = path.read_text()
    target = 'if read_only || retire.recv().is_err() {'
    assert text.count(target) == 1, path
    path.write_text(text.replace(target, 'if read_only || retire.recv().is_err()'
                                 ' || std::env::var_os("TIDEFS_QA_FOREGROUND_TRANSFER").is_some() {'))
    sys.exit(0)
assert mode in ('edit', 'read', 'payload', 'deadline', 'terminal-hole')
insert(source / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs',
       '        turn.wait(event, remaining);', '''        if let Some(dir) = std::env::var_os("TIDEFS_QA_LEAF_WAKE") {
            std::fs::File::create(std::path::PathBuf::from(dir).join("turn-waiting"))
                .expect("QA checkpoint wait marker");
        }
''')
if mode == 'terminal-hole':
    backend = source / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs'
    text = backend.read_text()
    target = '        turn.wait(event, remaining);\n'
    assert text.count(target) == 1, backend
    backend.write_text(text.replace(target, target + """        if let Some(dir) = std::env::var_os("TIDEFS_QA_LEAF_WAKE") {
            use std::io::Read as _;
            let dir = std::path::PathBuf::from(dir);
            let mut gate = std::fs::File::open(dir.join("decode-release"))
                .expect("QA checkpoint release FIFO");
            std::fs::File::create(dir.join("checkpoint-wake-held")).expect("QA held wake marker");
            let mut release = [0];
            gate.read_exact(&mut release).expect("QA checkpoint release byte");
            assert_eq!(release, [b'g']);
        }
"""))
    sys.exit(0)
if mode == 'deadline':
    backend = source / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs'
    text = backend.read_text()
    target = '        turn.wait(event, remaining);\n'
    assert text.count(target) == 1, backend
    backend.write_text(text.replace(target, target + '''        if let Some(dir) = std::env::var_os("TIDEFS_QA_LEAF_WAKE") {
            std::fs::File::create(std::path::PathBuf::from(dir).join("turn-woke"))
                .expect("QA checkpoint wake marker");
        }
'''))
    sys.exit(0)
if mode == 'read':
    target = '        for (leaf, observed) in leaves.iter_mut().zip(observed) {'
    indent = '        '
elif mode == 'payload':
    target = '        let mut rows = rows.into_iter();'
    indent = '        '
else:
    target = '                let leaf = decode_fresh_volume_leaf(bytes).ok()?;'
    indent = '                '
hook = '''if let Some(dir) = std::env::var_os("TIDEFS_QA_LEAF_WAKE") {
    use std::io::Read as _;
    let dir = std::path::PathBuf::from(dir);
    if std::fs::remove_file(dir.join("decode-arm")).is_ok() {
        let mut gate = std::fs::File::open(dir.join("decode-release"))
            .expect("QA decode release FIFO");
        std::fs::File::create(dir.join("decode-held")).expect("QA held decode marker");
        let mut release = [0];
        gate.read_exact(&mut release).expect("QA decode release byte");
        assert_eq!(release, [b'g']);
    }
}
'''
insert(source / 'crates/tidefs-pool-runtime/src/lib.rs', target,
       ''.join(indent + line for line in hook.splitlines(keepends=True)))
