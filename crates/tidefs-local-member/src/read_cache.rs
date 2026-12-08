// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable data-only cache. No named index, replay, or recovery dependency.
use super::*;
use rustix::fs::{open, openat, Mode, OFlags};
use std::os::unix::fs::MetadataExt;
use std::sync::Mutex;

const SLOTS: usize = 256;

#[repr(align(4096))]
struct Sector([u8; FRAME_BYTES]);

#[derive(Clone, Copy, Default)]
struct Slot {
    seen: Option<FrameRef>,
    resident: Option<FrameRef>,
}

pub(super) struct ReadCache {
    file: File,
    _dir: File,
    slots: Mutex<[Slot; SLOTS]>,
}

impl ReadCache {
    pub(super) fn open(path: &Path) -> Result<Self, Error> {
        let dir = File::from(open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(io::Error::from)?);
        let meta = dir.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(Error::UnsupportedBacking);
        }
        import::local_backing(&dir)?;
        import::lock(&dir, true)?;
        let file = File::from(openat(
            &dir,
            ".",
            OFlags::TMPFILE | OFlags::EXCL | OFlags::RDWR | OFlags::DIRECT | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(io::Error::from)?);
        // Reserve bounded storage before enabling fills; no filesystem space
        // must be allocated by a cache put while serving a request.
        rustix::fs::fallocate(
            &file,
            rustix::fs::FallocateFlags::empty(),
            0,
            (SLOTS * FRAME_BYTES) as u64,
        )
        .map_err(io::Error::from)?;
        Ok(Self {
            file,
            _dir: dir,
            slots: Mutex::new([Slot::default(); SLOTS]),
        })
    }

    pub(super) fn read(&self, reader: &MemberReader, place: &FramePlacement) -> Result<Vec<u8>, Error> {
        // Never allow an alternate copy to relax placement validation or to
        // replace reads from another carrier's authoritative pack.
        reader.check_placement(place)?;
        if reader.layout.external(place) || place.frame.key.kind != tidefs_canonical_frame::Kind::Data {
            return reader.read_frame(place);
        }
        let frame = place.frame;
        let slot = usize::from(frame.digest[0]);
        let offset = (slot * FRAME_BYTES) as u64;
        let Ok(mut slots) = self.slots.try_lock() else {
            return reader.read_frame(place);
        };
        let row = &mut slots[slot];
        let mut bytes = Sector([0; FRAME_BYTES]);
        let mut fill = row.seen == Some(frame);
        if row.resident == Some(frame) {
            if self.file.read_at(&mut bytes.0, offset).is_ok_and(|n| n == FRAME_BYTES) {
                if let Ok(payload) = verify(&frame, &bytes.0) {
                    return Ok(payload.to_vec());
                }
            }
            // Forget a bad copy before falling back to the exact member read.
            row.resident = None;
            fill = true;
        }
        reader.read_verified_local_frame(place, &mut bytes.0)?;
        // One-pass traffic never writes to the cache. Publish only one whole
        // successful sector write; a failed/partial write leaves no index hit.
        row.seen = Some(frame);
        if fill {
            row.resident = None;
            if self.file.write_at(&bytes.0, offset).is_ok_and(|n| n == FRAME_BYTES) {
                row.resident = Some(frame);
            }
        }
        let start = tidefs_canonical_frame::HEADER_BYTES;
        Ok(bytes.0[start..start + frame.payload_len as usize].to_vec())
    }
}
