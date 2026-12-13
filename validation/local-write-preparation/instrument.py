#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Insert a one-shot wait in a disposable source copy, never the product build."""
from pathlib import Path
import sys


target = Path(sys.argv[1]) / "crates/tidefs-local-filesystem/src/encoding.rs"
mode = sys.argv[2:]
assert mode in ([], ["--queue-cut"], ["--append-decode-cut"])
if mode == ["--append-decode-cut"]:
    target = target.with_name("content.rs")
text = target.read_text()
if mode == ["--append-decode-cut"]:
    start = text.index("fn try_validate_chunk_bytes_with_get(")
    cut = text.index("    if checksum64(raw_bytes)", start)
else:
    start = text.index("pub(crate) fn encode_content_chunk(")
    body = ") -> Result<Vec<u8>> {\n"
    cut = text.index(body, start) + len(body)
assert "TIDEFS_QA_PREP_CUT" not in text
hook = '''    if let Some(dir) = std::env::var_os("TIDEFS_QA_PREP_CUT") {
        use std::io::Read as _;
        let dir = std::path::PathBuf::from(dir);
        let target = std::env::var("TIDEFS_QA_PREP_CHUNK").ok();
        if target.as_deref().is_none_or(|value| value.parse::<u64>().ok() == Some(chunk_index))
            && std::fs::rename(dir.join("arm"), dir.join("claimed")).is_ok()
        {
            let suffix = std::fs::read_to_string(dir.join("claimed")).expect("QA arm contents");
            let mut gate = std::fs::File::open(dir.join(format!("release{suffix}"))).expect("QA release FIFO");
            std::fs::File::create(dir.join(format!("held{suffix}"))).expect("QA held marker");
            let mut byte = [0];
            gate.read_exact(&mut byte).expect("QA release byte");
            assert_eq!(byte, [b'g']);
        }
    }
'''
if mode == ["--append-decode-cut"]:
    hook = hook.replace("Some(chunk_index)", "Some(chunk_ref.chunk_index)")
target.write_text(text[:cut] + hook + text[cut:])

if mode == ["--queue-cut"]:
    target = target.with_name("lib.rs")
    text = target.read_text()
    start = text.index("    fn flush_open_handle(")
    cut = text.index("drop(owner);\n", start) + len("drop(owner);\n")
    assert text[cut:].lstrip().startswith(("lane.wait(ticket);", "let permit = lane.wait(ticket);", "let permit = lane.lock()"))
    hook = '''            if let Some(dir) = std::env::var_os("TIDEFS_QA_PREP_CUT") {
                use std::io::Read as _;
                let dir = std::path::PathBuf::from(dir);
                if std::fs::rename(dir.join("wait-arm"), dir.join("wait-claimed")).is_ok() {
                    let mut gate = std::fs::File::open(dir.join("release.waiter")).expect("QA waiter FIFO");
                    std::fs::File::create(dir.join("held.waiter")).expect("QA held waiter");
                    let mut byte = [0];
                    gate.read_exact(&mut byte).expect("QA release byte");
                    assert_eq!(byte, [b'g']);
                }
            }
'''
    target.write_text(text[:cut] + hook + text[cut:])
