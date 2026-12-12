#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Mark a reserved turn and hold leaf decoding in a disposable source copy."""
from pathlib import Path
import sys


def insert(path, target, hook):
    text = path.read_text()
    assert text.count(target) == 1 and 'TIDEFS_QA_LEAF_WAKE' not in text, path
    path.write_text(text.replace(target, hook + target))


source = Path(sys.argv[1])
insert(source / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs',
       '        turn.wait(event, remaining);', '''        if let Some(dir) = std::env::var_os("TIDEFS_QA_LEAF_WAKE") {
            std::fs::File::create(std::path::PathBuf::from(dir).join("turn-waiting"))
                .expect("QA checkpoint wait marker");
        }
''')
insert(source / 'crates/tidefs-pool-runtime/src/lib.rs',
       '                let leaf = decode_fresh_volume_leaf(bytes).ok()?;', '''                if let Some(dir) = std::env::var_os("TIDEFS_QA_LEAF_WAKE") {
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
''')
