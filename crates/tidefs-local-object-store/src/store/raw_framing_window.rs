// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::io;

// A wide directory has many small frames. Keep one bounded window for a
// cold scan only; strict verification and online replay read independently.
const WINDOW_BYTES: usize = 16 * 1024;

pub(super) struct Window {
    bytes: Box<[u8]>,
    start: u64,
    valid: usize,
}

impl Window {
    pub(super) fn new() -> Self {
        Self {
            bytes: vec![0; WINDOW_BYTES].into_boxed_slice(),
            start: 0,
            valid: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.valid = 0;
    }

    pub(super) fn read_at(
        &mut self,
        offset: u64,
        dest: &mut [u8],
        span_end: u64,
        mut read: impl FnMut(&mut [u8], u64) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(slice) = offset
            .checked_sub(self.start)
            .and_then(|at| usize::try_from(at).ok())
            .and_then(|at| self.bytes[..self.valid].get(at..at.checked_add(dest.len())?))
        {
            dest.copy_from_slice(slice);
            return Ok(());
        }
        let count = span_end.saturating_sub(offset).min(WINDOW_BYTES as u64) as usize;
        if count > dest.len() {
            // Failed speculation must supply no data, even if a partial
            // read overwrote bytes that were valid for a previous request.
            self.clear();
            if read(&mut self.bytes[..count], offset).is_ok() {
                self.start = offset;
                self.valid = count;
                dest.copy_from_slice(&self.bytes[..dest.len()]);
                return Ok(());
            }
        }
        read(dest, offset)
    }
}
