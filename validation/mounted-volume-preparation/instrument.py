#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold one volume write stage in a disposable source copy."""
from pathlib import Path
import sys

if sys.argv[2:] == ['mixed-credit']:
    root = Path(sys.argv[1])
    owner = root / 'crates/tidefs-local-filesystem/src/lib.rs'
    text = owner.read_text()
    helper = """
fn qa_hold_prepared_flush(file: bool) {
    use std::io::Read as _;
    let Some(dir) = std::env::var_os("TIDEFS_QA_MIXED_CREDIT") else { return; };
    let dir = std::path::PathBuf::from(dir);
    let suffixes: &[&str] = if file { &[".file"] } else { &["", ".second"] };
    for suffix in suffixes {
        let named = |name| dir.join(format!("{name}{suffix}"));
        if std::fs::rename(named("arm"), named("claimed")).is_ok() {
            let mut gate = std::fs::File::open(named("release")).expect("QA release FIFO");
            std::fs::File::create(named("held")).expect("QA held marker");
            let mut byte = [0];
            gate.read_exact(&mut byte).expect("QA release byte");
            assert_eq!(byte, [b'g']);
            return;
        }
    }
}
"""
    # Hold after both captures, before either reaches the existing publisher.
    file = '        let prepared = image.encode();\n'
    assert text.count(file) == 1
    text = text.replace(file, file + '''        if matches!(&prepared, Ok(Some(_))) {
            qa_hold_prepared_flush(true);
        }
''')
    at = text.index('            let mut owner = self.lock_selected();\n            let inventory_retirement_active',
                    text.index('pub fn flush_mounted_volume('))
    text = text[:at] + '            qa_hold_prepared_flush(false);\n' + text[at:]
    owner.write_text(text + helper)

    turn = root / 'crates/tidefs-pool-runtime/src/writeback_preparation.rs'
    if turn.exists():
        text = turn.read_text()
        entry = '        let ticket = state.next;\n'
        assert text.count(entry) == 1
        turn.write_text(text.replace(entry, """
        if state.held == self.limit {
            if let Some(dir) = std::env::var_os("TIDEFS_QA_MIXED_CREDIT") {
                let dir = std::path::PathBuf::from(dir);
                if dir.join("arm.second").exists() {
                    std::fs::File::create(dir.join("queued.second")).expect("QA queue marker");
                }
            }
        }
""" + entry))
    sys.exit(0)

path = Path(sys.argv[1]) / 'crates/tidefs-pool-runtime/src/lib.rs'
text = path.read_text()
mode = sys.argv[2:]
assert mode in ([], ['copy'], ['scan'], ['scan-wide'], ['plan'], ['plan-zero'], ['plan-wide'],
                ['flush-discard'], ['flush-map'], ['flush-map-top'], ['flush-map-level-two'], ['flush-map-level-three'],
                ['flush-semantic'], ['span-decode']), 'unknown gate mode'
if mode == ['span-decode']:
    path = path.with_name('volume_ranges.rs')
    text = path.read_text()
if mode == ['copy']:
    cut = text.index('leaf.edits.insert(block, bytes.map(Box::<[u8]>::from));')
elif mode in (['plan'], ['plan-zero'], ['plan-wide']):
    # This scan is under the owner on the baseline and in the shared leaf
    # planner on the candidate. Arm only after staging the first write.
    cut = text.index('let previous_edits = source.edits.len();')
elif mode == ['flush-discard']:
    cut = text.index('let mut spans = dirty.base.clone();', text.index('    fn prepare_dirty_leaf('))
elif mode in (['flush-map'], ['flush-map-top'], ['flush-map-level-two'], ['flush-map-level-three']):
    cut = text.index('let bytes = encode_volume_map_node(node);', text.index('fn encode_volume_map_ref('))
elif mode == ['flush-semantic']:
    cut = text.index('let geometry = root.geometry;', text.index('fn encode_volume_root('))
elif mode == ['span-decode']:
    cut = text.index('decode_rows(bytes, Vec::with_capacity, Vec::push)')
elif not mode:
    cut = text.index('let digest = *blake3::hash(&payload).as_bytes();', text.index('    fn prepare_volume_write('))
assert 'TIDEFS_QA_VOLUME_PREPARE' not in text
hook = '''if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
    use std::io::Read as _;
    let dir = std::path::PathBuf::from(dir);
    let suffix = match payload.first() {
        Some(b'D') => ".second",
        Some(b'E') => ".third",
        _ => "",
    };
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
if mode:
    start = hook.index('    let suffix = match')
    end = hook.index('    let named', start)
    hook = hook[:start] + '    let suffix = "";\n' + hook[end:]
map_gate_level = {'flush-map-top': 1, 'flush-map-level-two': 2, 'flush-map-level-three': 3}
if mode and mode[0] in map_gate_level:
    level = map_gate_level[mode[0]]
    hook = f'if node.level == {level} {{\n' + ''.join('    ' + line for line in hook.splitlines(keepends=True)) + '}\n'
if mode in (['scan'], ['scan-wide']):
    signature = 'fn volume_block_has_data(bytes: &[u8]) -> bool {\n'
    scan = 'bytes.iter().any(|&v| v != 0)'
    if signature not in text:
        old = '.filter(|bytes| ' + scan + ')'
        assert text.count(old) == 1, 'baseline scanner must have exactly one call site'
        text = text.replace(old, '.filter(|bytes| volume_block_has_data(bytes))')
        text += '\n' + signature + '    ' + scan + '\n}\n'
    cut = text.index(signature) + len(signature) + 4
    assert text[cut:].startswith(scan), 'gate must precede the same zero detector'
indent = text[text.rfind('\n', 0, cut) + 1:cut]
path.write_text(text[:cut] + hook.replace('\n', '\n' + indent) + text[cut:])
if mode == ['plan-zero']:
    backend = Path(sys.argv[1]) / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs'
    text = backend.read_text()
    body = text.index('        self.ensure_clustered_authority()?;', text.index('    fn zero_blocks('))
    hook = '''        if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
            let dir = std::path::PathBuf::from(dir);
            if dir.join("arm").exists() {
                std::fs::write(dir.join("zero-callback"), format!("{start_block} {block_count}"))
                    .expect("QA zero/discard marker");
            }
        }
'''
    backend.write_text(text[:body] + hook + text[body:])
if mode in (['scan-wide'], ['plan-wide'], ['span-decode']):
    backend = Path(sys.argv[1]) / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs'
    text = backend.read_text()
    body = text.index('                let write = tidefs_pool_runtime::ClassifiedVolumeWrite::classify(payload);')
    hook = '''                if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
                    let dir = std::path::PathBuf::from(dir);
                    if dir.join("arm").exists() {
                        std::fs::write(dir.join("write-range"), format!("{start_block} {}", payload.len()))
                            .expect("QA write range marker");
                    }
                }
'''
    backend.write_text(text[:body] + hook + text[body:])
if mode:
    sys.exit(0)

# Older sources have no credit queue. Their third block reaches the hash
# under the owner; on the candidate, first witness the actual queue entry.
owner = path.parents[2] / 'tidefs-local-filesystem/src/lib.rs'
text = owner.read_text()
if 'let _permit = permit.unwrap_or_else(|| credits.wait(ticket));' in text:
    cut = text.index('            let _permit = permit.unwrap_or_else(|| credits.wait(ticket));')
    hook = '''            if permit.is_none() {
                if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
                    let dir = std::path::PathBuf::from(dir);
                    if dir.join("arm.third").exists() {
                        std::fs::File::create(dir.join("queued.third")).expect("QA queue marker");
                    }
                }
            }
'''
    owner.write_text(text[:cut] + hook + text[cut:])
elif 'struct VolumePreparationCredits' in text:
    start = text.index('impl VolumePreparationCredits {')
    cut = text.index('        let mut state = self.ready.wait_while', start)
    hook = '''        if state.held == 2 {
            if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
                let dir = std::path::PathBuf::from(dir);
                if dir.join("arm.third").exists() {
                    std::fs::File::create(dir.join("queued.third")).expect("QA queue marker");
                }
            }
        }
'''
    owner.write_text(text[:cut] + hook + text[cut:])
