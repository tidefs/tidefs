#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Install private timing scopes without changing read checks or callers."""

import argparse
from pathlib import Path


MODULE = '''// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::cell::RefCell;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy)]
pub enum Phase {
    ReceiptBefore, ReceiptAfter, MemberRead, Payload64, Trailer,
    PlacementDigest, Filesystem, ReplyCopy,
}
const COUNT: usize = Phase::ReplyCopy as usize + 1;
const LIMIT: usize = 2048;

struct Sample {
    timestamp: u128,
    start: Instant,
    elapsed_total: u128,
    elapsed: [u128; COUNT],
    calls: [u32; COUNT],
}

struct Trace {
    enabled: bool,
    active: Option<Sample>,
    rows: Vec<Sample>,
}

impl Drop for Trace {
    fn drop(&mut self) {
        for row in &self.rows {
            eprintln!("QA_BUFFERED {} {} {:?} {:?}",
                      row.timestamp, row.elapsed_total, row.elapsed, row.calls);
        }
        if self.enabled && !self.rows.is_empty() {
            eprintln!("QA_BUFFERED complete {}", self.rows.len());
        }
    }
}

thread_local! {
    static TRACE: RefCell<Trace> = RefCell::new(Trace {
        enabled: std::env::var_os("TIDEFS_QA_BUFFERED_DIGEST").is_some(),
        active: None, rows: Vec::new(),
    });
}

pub struct Chunk;
impl Chunk {
    pub fn begin() -> Option<Self> {
        TRACE.with(|trace| {
            let mut trace = trace.borrow_mut();
            if !trace.enabled { return None; }
            assert!(trace.active.is_none() && trace.rows.len() < LIMIT);
            trace.active = Some(Sample {
                timestamp: SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
                start: Instant::now(), elapsed_total: 0, elapsed: [0; COUNT], calls: [0; COUNT],
            });
            Some(Self)
        })
    }

    pub fn finish(self) {
        TRACE.with(|trace| {
            let mut trace = trace.borrow_mut();
            let mut row = trace.active.take().unwrap();
            row.elapsed_total = row.start.elapsed().as_nanos();
            trace.rows.push(row);
        });
    }
}
impl Drop for Chunk {
    fn drop(&mut self) {
        TRACE.with(|trace| { trace.borrow_mut().active = None; });
    }
}

pub struct Span(Phase, Instant);
impl Span {
    pub fn start(phase: Phase) -> Option<Self> {
        TRACE.with(|trace| trace.borrow().active.is_some().then(|| Self(phase, Instant::now())))
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        let elapsed = self.1.elapsed().as_nanos();
        TRACE.with(|trace| {
            if let Some(row) = &mut trace.borrow_mut().active {
                row.elapsed[self.0 as usize] += elapsed;
                row.calls[self.0 as usize] += 1;
            }
        });
    }
}
'''


def patch(root):
    store = root / 'crates/tidefs-local-object-store/src'
    fs = root / 'crates/tidefs-local-filesystem/src'
    path = store / 'qa_buffered_digest.rs'
    assert not path.exists()
    sources = {}

    def edit(path, start, old, new):
        text = sources.get(path) or path.read_text()
        cut = text.index(start)
        assert text[cut:].count(old) == 1, (path, start, old)
        sources[path] = text[:cut] + text[cut:].replace(old, new, 1)

    edit(store / 'lib.rs', 'pub mod store;', 'pub mod store;',
         '#[doc(hidden)]\npub mod qa_buffered_digest;\npub mod store;')
    edit(store / 'store.rs', '    fn read_raw_record_tail_with_read(',
         '''        read.read_at(file, &mut header, location.record_offset)
            .map_err(|source| io_error("read_exact_at header", path, source))?;

        let record''',
         '''        {
            let _span = crate::qa_buffered_digest::Span::start(crate::qa_buffered_digest::Phase::MemberRead);
            read.read_at(file, &mut header, location.record_offset)
                .map_err(|source| io_error("read_exact_at header", path, source))?;
        }

        let record''')
    edit(store / 'store.rs', '    fn read_raw_record_tail_with_read(',
         '''        read.read_at(file, &mut tail, range.payload_offset)
            .map_err(|source| io_error("read_exact_at record", path, source))?;''',
         '''        {
            let _span = crate::qa_buffered_digest::Span::start(crate::qa_buffered_digest::Phase::MemberRead);
            read.read_at(file, &mut tail, range.payload_offset)
                .map_err(|source| io_error("read_exact_at record", path, source))?;
        }''')
    edit(store / 'store.rs', 'fn verify_stored_record_tail(',
         '''    let actual = checksum64(payload);
    if actual != header.payload_checksum {''',
         '''    let phase = (payload.len() >= 65536).then(|| {
        crate::qa_buffered_digest::Span::start(crate::qa_buffered_digest::Phase::Payload64)
    });
    let actual = checksum64(payload);
    drop(phase);
    if actual != header.payload_checksum {''')
    edit(store / 'store.rs', 'pub(crate) fn verify_integrity_trailer_v2(',
         '    let actual = production_integrity_digests_v2(record, header, payload, footer);',
         '''    let phase = (payload.len() >= 65536).then(|| {
        crate::qa_buffered_digest::Span::start(crate::qa_buffered_digest::Phase::Trailer)
    });
    let actual = production_integrity_digests_v2(record, header, payload, footer);
    drop(phase);''')
    edit(store / 'pool/mod.rs', '    fn read_current_checked_payload_from_indices(',
         '''            let wire = map_strict_read_object_io(
                self.devices[0].get(receipt_key),''',
         '''            let _span = crate::qa_buffered_digest::Span::start(crate::qa_buffered_digest::Phase::ReceiptBefore);
            let wire = map_strict_read_object_io(
                self.devices[0].get(receipt_key),''')
    edit(store / 'pool/mod.rs', '    fn verify_strict_single_raw_receipt_reread(',
         '''        let wire = map_strict_read_object_io(
            self.devices[0].get(receipt_key),''',
         '''        let _span = crate::qa_buffered_digest::Span::start(crate::qa_buffered_digest::Phase::ReceiptAfter);
        let wire = map_strict_read_object_io(
            self.devices[0].get(receipt_key),''')
    edit(store / 'pool/mod.rs', '    fn get_replicated_with_receipt_strict(',
         '''                    let digest = digest32(&bytes);
                    ((bytes, checksum), digest)''',
         '''                    let _span = crate::qa_buffered_digest::Span::start(crate::qa_buffered_digest::Phase::PlacementDigest);
                    let digest = digest32(&bytes);
                    ((bytes, checksum), digest)''')
    edit(fs / 'content.rs', '    fn read_chunk_with_redirect(',
         '        if checksum.unwrap_or_else(|| checksum64(&bytes)) != chunk_ref.checksum {',
         '''        let _span = tidefs_local_object_store::qa_buffered_digest::Span::start(
            tidefs_local_object_store::qa_buffered_digest::Phase::Filesystem,
        );
        if checksum.unwrap_or_else(|| checksum64(&bytes)) != chunk_ref.checksum {''')
    edit(fs / 'content.rs', 'fn read_manifest_range(',
         '        let chunk = read_chunk(manifest.inode_id, row)?;',
         '''        use tidefs_local_object_store::qa_buffered_digest::{Chunk, Phase, Span};
        let trace = Chunk::begin();
        let chunk = read_chunk(manifest.inode_id, row)?;
        let copy = Span::start(Phase::ReplyCopy);''')
    edit(fs / 'content.rs', 'fn read_manifest_range(',
         '        out.extend_from_slice(bytes);',
         '''        out.extend_from_slice(bytes);
        drop(copy);
        if let Some(trace) = trace { trace.finish(); }''')
    for target, text in sources.items():
        target.write_text(text)
    path.write_text(MODULE)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    patch(parser.parse_args().source)
