#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Insert a one-shot encoder wait in a disposable source copy, never the product build."""
from pathlib import Path
import sys


target = Path(sys.argv[1]) / "crates/tidefs-local-filesystem/src/encoding.rs"
text = target.read_text()
start = text.index("pub(crate) fn encode_content_chunk(")
cut = text.index("    policy\n", start)
assert "TIDEFS_QA_PREP_CUT" not in text
hook = '''    if let Some(dir) = std::env::var_os("TIDEFS_QA_PREP_CUT") {
        use std::io::Read as _;
        let dir = std::path::PathBuf::from(dir);
        if std::fs::rename(dir.join("arm"), dir.join("claimed")).is_ok() {
            let suffix = std::fs::read_to_string(dir.join("claimed")).expect("QA arm contents");
            let mut gate = std::fs::File::open(dir.join(format!("release{suffix}"))).expect("QA release FIFO");
            std::fs::File::create(dir.join(format!("held{suffix}"))).expect("QA held marker");
            let mut byte = [0];
            gate.read_exact(&mut byte).expect("QA release byte");
            assert_eq!(byte, [b'g']);
        }
    }
'''
target.write_text(text[:cut] + hook + text[cut:])
