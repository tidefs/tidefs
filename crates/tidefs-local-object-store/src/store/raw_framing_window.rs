// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::io;

// A wide directory has many small frames. Keep one bounded window for a
// cold scan only; strict verification and online replay read independently.
const WINDOW_BYTES: usize = 16 * 1024;

// If every adjacent payload is large we would copy almost a full window
// for each exact pair, and never reach the next footer from that window.
pub(super) fn dense_frame(frame_bytes: u64) -> bool {
    frame_bytes <= WINDOW_BYTES as u64 / 4
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_window_is_reused_and_never_extends_past_span() {
        let mut window = Window::new();
        let mut reads = Vec::new();
        let mut read = |dest: &mut [u8], offset: u64| {
            reads.push((offset, dest.len()));
            for (i, dst) in dest.iter_mut().enumerate() {
                *dst = (i as u64 + offset) as u8;
            }
            Ok(())
        };
        let mut bytes = [0; 4];
        window.read_at(42, &mut bytes, 60, &mut read).unwrap();
        assert_eq!(bytes, [42, 43, 44, 45]);
        window.read_at(56, &mut bytes, 60, &mut read).unwrap();
        assert_eq!(bytes, [56, 57, 58, 59]);
        window.clear();
        window.read_at(56, &mut bytes, 60, &mut read).unwrap();
        assert_eq!(reads, [(42, 18), (56, 4)]);
    }

    #[test]
    fn failed_prefetch_cannot_supply_a_partial_or_old_window() {
        let mut window = Window::new();
        let mut bytes = [0; 4];
        window
            .read_at(0, &mut bytes, 40, |dest, _| {
                dest.fill(1);
                Ok(())
            })
            .unwrap();
        let mut reads = Vec::new();
        window
            .read_at(40, &mut bytes, 60, |dest, offset| {
                reads.push((offset, dest.len()));
                if dest.len() > 4 {
                    dest[..2].fill(2);
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                dest.fill(3);
                Ok(())
            })
            .unwrap();
        assert_eq!(bytes, [3; 4]);
        assert_eq!(reads, [(40, 20), (40, 4)]);
        let error = window
            .read_at(0, &mut bytes, 4, |_, _| Err(io::ErrorKind::Other.into()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
    }
}
