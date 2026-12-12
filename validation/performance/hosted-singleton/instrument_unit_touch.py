#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Separate first touching mapped pages from hashing the exact same unit."""

import argparse
from pathlib import Path

from instrument_dispatch_spans import patch


def main(root):
    host = 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
    patch(root, host, [
        ('Cell<[u128; 7]> = const { std::cell::Cell::new([0; 7]) }',
         'Cell<[u128; 8]> = const { std::cell::Cell::new([0; 8]) }'),
        ('-> [u128; 7] {\n    QA_VERIFY.with(|slot| slot.replace([0; 7]))',
         '-> [u128; 8] {\n    QA_VERIFY.with(|slot| slot.replace([0; 8]))'),
    ])
    patch(root, 'crates/tidefs-fuser/src/lib.rs', [
        ('Verify(u64, [u128; 7]),', 'Verify(u64, [u128; 8]),'),
        ('verify(id: u64, spans: [u128; 7])', 'verify(id: u64, spans: [u128; 8])'),
        ('Record::Verify(id, [a,b,c,d,e,f,g])', 'Record::Verify(id, [a,b,c,d,e,f,g,h])'),
        ('unit_verify {id} {a} {b} {c} {d} {e} {f} {g}', 'unit_verify {id} {a} {b} {c} {d} {e} {f} {g} {h}'),
    ])
    patch(root, 'crates/tidefs-local-object-store/src/store.rs', [
        ('''        crate::host_manifest_read::qa_verify(5);
        if blake3::hash(&payload[UNIT_PREFIX..]).as_bytes() != digest { return Err(corrupt()); }
        crate::host_manifest_read::qa_verify(6);''', '''        static TOUCH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let touch = *TOUCH.get_or_init(|| std::env::var_os("TIDEFS_QA_UNIT_TOUCH").is_some());
        let unit = &payload[UNIT_PREFIX..];
        crate::host_manifest_read::qa_verify(5);
        if touch {
            // The Linux fixture requires 4 KiB pages. Touch the first
            // byte and one byte per subsequent boundary, including the
            // possible extra final page of this unaligned unit.
            let first = 4096 - (unit.as_ptr() as usize % 4096);
            std::hint::black_box(unit[0]);
            for i in (first..unit.len()).step_by(4096) {
                std::hint::black_box(unit[i]);
            }
        }
        crate::host_manifest_read::qa_verify(6);
        if blake3::hash(unit).as_bytes() != digest { return Err(corrupt()); }
        crate::host_manifest_read::qa_verify(7);'''),
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
