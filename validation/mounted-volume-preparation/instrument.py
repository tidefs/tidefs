#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold the local volume payload hash in a disposable source copy."""
from pathlib import Path
import sys

path = Path(sys.argv[1]) / 'crates/tidefs-pool-runtime/src/lib.rs'
text = path.read_text()
cut = text.index('let digest = *blake3::hash(&payload).as_bytes();', text.index('    fn prepare_volume_write('))
indent = text[text.rfind('\n', 0, cut) + 1:cut]
assert 'TIDEFS_QA_VOLUME_PREPARE' not in text
hook = '''if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
    use std::io::Read as _;
    let dir = std::path::PathBuf::from(dir);
    let suffix = if payload.first() == Some(&b'D') { ".second" } else { "" };
    let named = |name| dir.join(format!("{name}{suffix}"));
    if std::fs::rename(named("arm"), named("claimed")).is_ok() {
        let mut gate = std::fs::File::open(named("release")).expect("QA release FIFO");
        std::fs::File::create(named("held")).expect("QA held marker");
        let mut byte = [0];
        gate.read_exact(&mut byte).expect("QA release byte");
        assert_eq!(byte, [b'g']);
    }
}
'''
path.write_text(text[:cut] + hook.replace('\n', '\n' + indent) + text[cut:])
