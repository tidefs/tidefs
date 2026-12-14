#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold one volume write stage in a disposable source copy."""
from pathlib import Path
import sys

if sys.argv[2:] == ['packed-pair-owner']:
    backend = Path(sys.argv[1]) / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs'
    text = backend.read_text()
    leader_wait = ('    let mut guard = lock_pool_runtime(runtime)?;\n    if let Some(mut peer) = leader.take_ready()'
                   if 'leader.take_ready()' in text else '    let owner = lock_pool_runtime(runtime);')
    for statement, marker, condition in (
        (leader_wait.lstrip(), 'leader-packed', 'early.is_some()'),
        ('*state = VolumeFlushHandoff::Offered(volume);', 'follower-offered',
         'matches!(&*state, VolumeFlushHandoff::Offered(parked) if parked.is_packed())'),
        ('let pinned = left.is_some() || right.is_some();' if 'let pinned = left.is_some() || right.is_some();' in text
         else 'drop(guard);\n                let [left, right] = if let Some(maps) = maps {', 'owner-released', 'true'),
    ):
        start = text.index('fn flush_ready_volume(')
        statement_start = text.index(statement, start)
        indent = text[text.rfind('\n', 0, statement_start) + 1:statement_start]
        # The leader marker must precede the owner wait. The follower's
        # marker follows handoff while its mutex still protects the offer.
        before = marker == 'leader-packed' or statement.startswith('drop(guard)')
        position = statement_start if before else statement_start + len(statement)
        hook = f'''if let Some(dir) = std::env::var_os("TIDEFS_QA_PACKED_PAIR") {{
    std::fs::write(std::path::Path::new(&dir).join("{marker}"), if {condition} {{ "true" }} else {{ "false" }})
        .expect("QA pair marker");
}}'''
        hook = '\n'.join(indent + line for line in hook.splitlines())
        if before:
            text = text[:position - len(indent)] + hook + '\n' + text[position - len(indent):]
        else:
            text = text[:position] + '\n' + hook + text[position:]
    backend.write_text(text)
    sys.exit(0)

path = Path(sys.argv[1]) / 'crates/tidefs-pool-runtime/src/lib.rs'
text = path.read_text()
mode = sys.argv[2:]
assert mode in ([], ['copy'], ['scan'], ['scan-wide'], ['plan'], ['plan-zero'], ['plan-wide'],
                ['flush-discard'], ['flush-map'], ['flush-map-top'], ['flush-map-level-two'], ['flush-map-level-three'],
                ['flush-semantic'], ['flush-pack'], ['flush-pack-overflow'], ['flush-pack-credit'], ['flush-pack-follower'], ['span-decode']), 'unknown gate mode'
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
    start = text.index('fn encode_volume_root(')
    end = text.index('\n}', start)
    statement = ('volume_root_wire::Volume {' if 'volume_root_wire::Volume {' in text[start:end]
                 else 'let geometry = root.geometry;')
    cut = text.index(statement, start, end)
elif mode == ['span-decode']:
    cut = text.index('decode_rows(bytes, Vec::with_capacity, Vec::push)')
elif mode in ([], ['flush-pack'], ['flush-pack-overflow'], ['flush-pack-credit'], ['flush-pack-follower']):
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
if mode == ['flush-pack-overflow']:
    # Match the exact serial writes, never either member of the pair.
    import hashlib
    def prefix(label):
        return list(hashlib.shake_256(f"standalone sibling {label}-overwrite".encode()).digest(8))

    serial = f'if payload.starts_with(&{prefix("serial")}) {{\n' + hook + '}\n'
    queued = hook.replace('let suffix = "";', 'let suffix = ".queued";')
    hook = serial + f'if payload.starts_with(&{prefix("queued")}) {{\n' + queued + '}\n'
if mode == ['flush-pack-credit']:
    import hashlib
    def prefix(label):
        return list(hashlib.shake_256(f"standalone sibling {label}-overwrite".encode()).digest(8))

    serial = hook.replace('let suffix = "";', 'let suffix = ".serial";')
    hook = f'if payload.starts_with(&{prefix("primary")}) {{\n' + hook + '}\n' + (
        f'if payload.starts_with(&{prefix("serial")}) {{\n' + serial + '}\n')
if mode == ['flush-pack-follower']:
    import hashlib
    prefix = list(hashlib.shake_256(b"standalone sibling sibling-overwrite").digest(8))
    hook = f'if payload.starts_with(&{prefix}) {{\n' + hook + '}\n'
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
if mode == ['flush-pack-overflow']:
    backend = Path(sys.argv[1]) / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs'
    text = backend.read_text()
    position = text.index('            drop(ready);', text.index('ReadyVolumeFlush::Open => {'))
    backend.write_text(text[:position] + '''            if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
                std::fs::File::create(std::path::Path::new(&dir).join("paired"))
                    .expect("QA paired marker");
            }
''' + text[position:])
if mode == ['flush-pack-follower']:
    backend = Path(sys.argv[1]) / 'apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs'
    text = backend.read_text()
    position = text.index('    match &*ready {', text.index('fn flush_ready_volume('))
    backend.write_text(text[:position] + '''    if let Some(dir) = std::env::var_os("TIDEFS_QA_VOLUME_PREPARE") {
        use std::io::Write as _;
        std::fs::OpenOptions::new().append(true).create(true)
            .open(std::path::Path::new(&dir).join("offers")).unwrap().write_all(b"o").unwrap();
    }
''' + text[position:])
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
    write = text.index('    fn write_blocks(', text.index('impl BlockVolumeStorageBackend for PoolVolumeBackend'))
    mounted = text.index('            (PoolVolumeOwner::Mounted(owner), volume) => {', write)
    body = text.index('                let write =', mounted)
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
