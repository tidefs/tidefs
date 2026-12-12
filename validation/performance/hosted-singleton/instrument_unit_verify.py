#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Split owner sealed-unit verification in the deferred owner-loop trace."""

import argparse
from pathlib import Path

from instrument_dispatch_spans import patch


def main(root):
    host = 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
    patch(root, host, [
        ('type QaReadPost =', '''thread_local! {
    static QA_VERIFY: std::cell::Cell<[u128; 7]> = const { std::cell::Cell::new([0; 7]) };
}

/// Time exact substeps without printing inside read completion.
pub fn qa_verify(stage: usize) {
    QA_VERIFY.with(|slot| {
        let mut spans = slot.get();
        spans[stage] = qa_read_clock();
        slot.set(spans);
    });
}

/// Only consume spans on the exact successful current read reply.
pub fn qa_take_verify() -> [u128; 7] {
    QA_VERIFY.with(|slot| slot.replace([0; 7]))
}

type QaReadPost ='''),
        ('''        tidefs_linux_fsverity::SealedReadMap::new(&self.output, self.len).map(Some)''', '''        qa_verify(1);
        let mapped = tidefs_linux_fsverity::SealedReadMap::new(&self.output, self.len).map(Some);
        qa_verify(2);
        mapped'''),
    ])
    patch(root, 'crates/tidefs-local-object-store/src/pool/mod.rs', [
        ('''        let frames = if map_units {''', '''        if map_units { crate::host_manifest_read::qa_verify(0); }
        let frames = if map_units {'''),
        ('''        let raw = self.plan.accounting.observe(self.plan.lease.verify_host_frame(&plan.copy, raw))?;
        confirm_observed_read_receipt(raw, expected)?;
        let payload''', '''        if map_units { crate::host_manifest_read::qa_verify(3); }
        let raw = self.plan.accounting.observe(self.plan.lease.verify_host_frame(&plan.copy, raw))?;
        confirm_observed_read_receipt(raw, expected)?;
        if map_units { crate::host_manifest_read::qa_verify(4); }
        let payload'''),
    ])
    patch(root, 'crates/tidefs-local-object-store/src/store.rs', [
        ('''        if blake3::hash(&payload[UNIT_PREFIX..]).as_bytes() != digest { return Err(corrupt()); }''',
         '''        crate::host_manifest_read::qa_verify(5);
        if blake3::hash(&payload[UNIT_PREFIX..]).as_bytes() != digest { return Err(corrupt()); }
        crate::host_manifest_read::qa_verify(6);'''),
    ])
    patch(root, 'crates/tidefs-fuser/src/lib.rs', [
        ('''        Read(u64, u64, [u128; 9]),''', '''        Read(u64, u64, [u128; 9]),
        Verify(u64, [u128; 7]),'''),
        ('''    pub struct Span''','''    pub fn verify(id: u64, spans: [u128; 7]) {
        record(Record::Verify(id, spans));
    }

    pub struct Span'''),
        ('''                    Record::Read(key, id, [a,b,c,d,e,f,g,h,i])''', '''                    Record::Verify(id, [a,b,c,d,e,f,g]) =>
                        eprintln!("QA_DIRECT unit_verify {id} {a} {b} {c} {d} {e} {f} {g}"),
                    Record::Read(key, id, [a,b,c,d,e,f,g,h,i])'''),
    ])
    patch(root, 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs', [
        ('''                        fuser::qa_owner_loop::read(key, id,''', '''                        let verify = tidefs_local_object_store::host_manifest_read::qa_take_verify();
                        fuser::qa_owner_loop::verify(id, verify);
                        fuser::qa_owner_loop::read(key, id,'''),
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
