// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Private phase records on the guest's monotonic clock. No storage authority.
use rustix::time::{clock_gettime, ClockId};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, BufWriter, Write},
};

pub(super) fn now_if(enabled: bool) -> u64 {
    if !enabled {
        return 0;
    }
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[derive(Default)]
pub(super) struct Timing {
    pub(super) submit: u64,
    pub(super) ready: u64,
    pub(super) eligible: u64,
    pub(super) dispatch: u64,
    pub(super) host: [u64; 7],
}

pub(super) type Row = [u64; 16];

impl Timing {
    pub(super) fn row(&self, generation: u64, ino: u64, len: u32) -> Row {
        [
            generation,
            ino,
            u64::from(len),
            self.submit,
            self.ready,
            self.eligible,
            self.dispatch,
            now_if(true),
            u64::from(std::process::id()),
            self.host[0],
            self.host[1],
            self.host[2],
            self.host[3],
            self.host[4],
            self.host[5],
            self.host[6],
        ]
    }
}

pub(super) struct Trace(BufWriter<File>);

impl Trace {
    pub(super) fn open(path: OsString) -> io::Result<Self> {
        Ok(Self(BufWriter::with_capacity(
            64 * 1024,
            File::create_new(path)?,
        )))
    }

    pub(super) fn record(&mut self, row: Row) {
        let mut bytes = [0; 128];
        for (dst, n) in bytes.chunks_exact_mut(8).zip(row) {
            dst.copy_from_slice(&n.to_le_bytes());
        }
        if let Err(error) = self.0.write_all(&bytes) {
            eprintln!("compact owner trace: {error}");
        }
    }

    pub(super) fn finish(mut self) {
        if let Err(error) = self.0.flush() {
            eprintln!("compact owner trace: {error}");
        }
    }
}
