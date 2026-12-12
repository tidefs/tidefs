#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Capture bounded, deferred owner-loop timing on a disposable joined trace build."""

import argparse
from pathlib import Path

from instrument_dispatch_spans import patch


def main(root):
    fuse = 'crates/tidefs-fuser/src/'
    patch(root, fuse + 'lib.rs', [
        ('mod session;', '''mod session;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod qa_owner_loop {
    enum Record {
        Loop(&'static str, u128, u128),
        Read(u64, u64, [u128; 9]),
    }

    thread_local! {
        static RECORDS: std::cell::RefCell<Option<Vec<Record>>> = const { std::cell::RefCell::new(None) };
    }

    pub fn clock() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    }

    fn record(row: Record) {
        RECORDS.with_borrow_mut(|state| {
            let Some(rows) = state else { return; };
            assert!(rows.len() < rows.capacity(), "owner-loop fixture exhausted its bounded sample buffer");
            rows.push(row);
        });
    }

    pub fn read(key: u64, id: u64, stamps: [u128; 9]) {
        record(Record::Read(key, id, stamps));
    }

    pub struct Span(&'static str, u128);

    pub fn span(kind: &'static str) -> Span {
        Span(kind, clock())
    }

    impl Drop for Span {
        fn drop(&mut self) {
            record(Record::Loop(self.0, self.1, clock()));
        }
    }

    pub struct Dump;

    impl Dump {
        pub fn start() -> Self {
            if std::env::var_os("TIDEFS_QA_OWNER_LOOP").is_some() {
                RECORDS.with_borrow_mut(|rows| *rows = Some(Vec::with_capacity(4096)));
            }
            Self
        }
    }

    impl Drop for Dump {
        fn drop(&mut self) {
            let Some(rows) = RECORDS.with_borrow_mut(Option::take) else { return; };
            for row in rows {
                match row {
                    Record::Loop(kind, start, end) => eprintln!("QA_DIRECT owner_loop {kind} {start} {end}"),
                    Record::Read(key, id, [a,b,c,d,e,f,g,h,i]) =>
                        eprintln!("QA_DIRECT depth_owner {key} {id} {a} {b} {c} {d} {e} {f} {g} {h} {i}"),
                }
            }
        }
    }
}'''),
    ])
    patch(root, fuse + 'session.rs', [
        ('''    fn run_loop(&mut self) -> io::Result<()> {
        let demand''', '''    fn run_loop(&mut self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        let _dump = crate::qa_owner_loop::Dump::start();
        let demand'''),
        ('''                        req.dispatch(&mut self.dispatch);
                        continue;''', '''                        let _span = crate::qa_owner_loop::span("dispatch");
                        req.dispatch(&mut self.dispatch);
                        continue;'''),
        ('''                    if !self.ch.wait_for_kernel(completions, prefer_kernel, parked.len() < PARKED_LIMIT, timeout)? {''', '''                    let kernel = {
                        let _span = crate::qa_owner_loop::span("poll");
                        self.ch.wait_for_kernel(completions, prefer_kernel, parked.len() < PARKED_LIMIT, timeout)?
                    };
                    if !kernel {
                        let _span = crate::qa_owner_loop::span("complete");'''),
        ('''            match self.ch.receive(buf) {''', '''            let received = {
                #[cfg(target_os = "linux")]
                let _span = crate::qa_owner_loop::span("receive");
                self.ch.receive(buf)
            };
            match received {'''),
        ('''                        req.dispatch(&mut self.dispatch);
                    }''', '''                        #[cfg(target_os = "linux")]
                        let _span = crate::qa_owner_loop::span("dispatch");
                        req.dispatch(&mut self.dispatch);
                    }'''),
    ])
    adapter = 'apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs'
    patch(root, adapter, [
        ('''        for slot in 0..width { self.complete_hosted_read(slot); }''', '''        for slot in 0..width {
            let _span = fuser::qa_owner_loop::span("read_slot");
            self.complete_hosted_read(slot);
        }'''),
        ('''                        eprintln!("QA_DIRECT depth_owner {key} {id} {entered} {wire} {connected} {sending} {sent} {collection} {checked} {replying} {replied}");''',
         '''                        fuser::qa_owner_loop::read(key, id, [entered, wire, connected, sending,
                            sent, collection, checked, replying, replied]);'''),
    ])
    host = 'crates/tidefs-local-object-store/src/host_manifest_read.rs'
    patch(root, host, [
        ('''                    let sent = stream.write_all(&status.to_le_bytes());
                    if let Some((key, received, started, sealed))''', '''                    let sent = stream.write_all(&status.to_le_bytes());
                    let returned = qa_read_clock();
                    if let Some((key, received, started, sealed))'''),
        ('{sealed} {terminal}");', '{sealed} {terminal} {returned}");'),
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    main(parser.parse_args().source)
