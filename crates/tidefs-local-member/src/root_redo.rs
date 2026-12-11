// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The primary header binds the staged arena frames, and the backup
//! header binds a self-contained copy. Neither can publish a successor
//! with only its header durable. The entire arena batch and both header
//! copies must be confirmed before acknowledgment.
use super::*;
use std::io;

// Two protected roots plus the one candidate. A failed candidate is
// replaced in its own slot; it never consumes another generation.
pub(crate) use tidefs_canonical_frame::redo_layout::MAX_ROWS;
use tidefs_canonical_frame::{
    redo_layout::{relative, slot_start, SLOTS},
    redo_wire,
};

pub(crate) struct Seal {
    pub(super) bytes: Sector,
}
impl Seal {
    pub(crate) fn stamp(&self) -> RootStamp {
        RootStamp {
            generation: NonZeroU64::new(le_u64(&self.bytes, 56)).unwrap(),
            digest: self.bytes[CHECKSUM..].try_into().unwrap(),
        }
    }
    pub(crate) fn bind<'a>(
        &self,
        frames: impl ExactSizeIterator<Item = (FramePlacement, &'a Sector)>,
    ) -> Encoded {
        let count = frames.len();
        assert!(count <= MAX_ROWS);
        let mut bytes = vec![0; (1 + count) * FRAME_BYTES];
        bytes[..FRAME_BYTES].copy_from_slice(&self.bytes);
        let (header, data) = bytes.split_at_mut(FRAME_BYTES);
        let mut frames = frames;
        redo_wire::bind(
            header.try_into().unwrap(),
            data.chunks_exact_mut(FRAME_BYTES).map(|output| {
                let (p, sector) = frames.next().expect("batch length counted");
                output.copy_from_slice(sector);
                (p.offset, p.frame.digest)
            }),
            descriptor_hash,
        );
        Encoded {
            bytes,
            generation: self.stamp().generation,
        }
    }
    pub(super) fn write(&self, reader: &MemberReader) -> Result<(), Error> {
        Ok(self
            .bind(std::iter::empty())
            .write(&reader.file, reader.layout.backup())?)
    }
}

pub(crate) struct Encoded {
    bytes: Vec<u8>,
    generation: NonZeroU64,
}
impl Encoded {
    pub(crate) fn write(&self, file: &File, backup: u64) -> io::Result<()> {
        let mut readback = vec![0; self.bytes.len()];
        redo_wire::publish(
            self.generation,
            backup,
            &self.bytes,
            &mut readback,
            &mut Port(file),
        )
        .map_err(|error| match error {
            redo_wire::SealError::Io(e) => e,
            redo_wire::SealError::Bounds => io::Error::other("root redo outside reserved slot"),
            redo_wire::SealError::Readback => io::Error::other("root redo readback mismatch"),
        })
    }
}

struct Port<'a>(&'a File);
impl redo_wire::SealIo for Port<'_> {
    type Error = io::Error;

    fn store(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all_at(bytes, offset)
    }
    fn stabilize(&mut self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        return self.0.sync_data();
        #[cfg(not(target_os = "linux"))]
        self.0.sync_all()
    }
    fn read(&mut self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        self.0.read_exact_at(bytes, offset)
    }
}
struct Copy {
    record: Record,
    image: Sector,
    offsets: [u64; 2],
    present: [bool; 2],
}
impl Copy {
    fn rows(&self) -> impl ExactSizeIterator<Item = (u64, &[u8])> {
        rows(&self.image)
    }

    fn restore(&self, reader: &MemberReader) -> Result<(), Error> {
        if !self.present[1] {
            return Ok(()); // Selection already authenticated the arena batch.
        }
        let bytes =
            payload(&reader.file, &self.image, self.offsets[1])?.ok_or(Error::InvalidRoot)?;
        let mut seen = [0; FRAME_BYTES];
        for ((at, expected), frame) in self.rows().zip(bytes.chunks_exact(FRAME_BYTES)) {
            if reader.file.read_exact_at(&mut seen, at).is_err()
                || blake3::hash(&seen).as_bytes() != expected
            {
                store_copy(&reader.file, at, frame.try_into().unwrap())?;
            }
        }
        Ok(())
    }
}

fn rows(header: &Sector) -> impl ExactSizeIterator<Item = (u64, &[u8])> {
    redo_wire::rows(header).expect("owned redo has a bounded batch")
}

fn payload(file: &File, header: &Sector, at: u64) -> Result<Option<Vec<u8>>, Error> {
    let mut bytes = vec![0; rows(header).len() * FRAME_BYTES];
    file.read_exact_at(&mut bytes, at + BLOCK)?;
    if rows(header)
        .zip(bytes.chunks_exact(FRAME_BYTES))
        .all(|((_, expected), b)| blake3::hash(b).as_bytes() == expected)
    {
        return Ok(Some(bytes));
    }
    Ok(None)
}

fn arena(file: &File, header: &Sector) -> Result<Option<Vec<u8>>, Error> {
    let mut frames = vec![0; rows(header).len() * FRAME_BYTES];
    for ((off, expected), bytes) in rows(header).zip(frames.chunks_exact_mut(FRAME_BYTES)) {
        file.read_exact_at(bytes, off)?;
        if blake3::hash(bytes).as_bytes() != expected {
            return Ok(None);
        }
    }
    Ok(Some(frames))
}

pub(crate) fn read_repair(
    reader: &MemberReader,
    placement: &FramePlacement,
) -> Result<Option<Sector>, Error> {
    let generation = placement.allocation_generation;
    let rel = relative(generation);
    let off = reader.layout.backup() + rel;
    let Some((record, header)) = read_copy_header(reader, rel, off)? else {
        return Ok(None);
    };
    if record.root.stamp.generation != generation {
        return Ok(None);
    }
    let Some(index) = rows(&header)
        .position(|(at, hash)| at == placement.offset && hash == placement.frame.digest)
    else {
        return Ok(None);
    };
    Ok(payload(&reader.file, &header, off)?.map(|bytes| {
        bytes[index * FRAME_BYTES..(index + 1) * FRAME_BYTES]
            .try_into()
            .unwrap()
    }))
}

fn read_copy_header(
    reader: &MemberReader,
    rel: u64,
    off: u64,
) -> Result<Option<(Record, Sector)>, Error> {
    let mut header = [0; FRAME_BYTES];
    reader.file.read_exact_at(&mut header, off)?;
    let mut body = [0; FRAME_BYTES];
    let decoded = redo_wire::decode(
        &header,
        &mut body,
        reader.identity,
        reader.layout.backup(),
        rel,
        descriptor_hash,
    )
    .map_err(|_| Error::InvalidRoot)?;
    decoded
        .map(|(descriptor, digest)| {
            Ok((
                record_from_descriptor(reader.identity, reader.layout, descriptor, digest)?,
                header,
            ))
        })
        .transpose()
}

pub(super) struct Scan {
    /// Youngest complete redo and its predecessor. The remaining slot ensures
    /// neither of these copies is overwritten by the next commit attempt.
    kept: Vec<Copy>,
}
impl Scan {
    // The held scan deliberately authenticates only headers. Unlike a
    // foreground edit, a flush must confirm the complete retained copies.
    pub(super) fn confirm_backups(&self, reader: &MemberReader) -> Result<(), Error> {
        let confirm = |copy: &Copy| {
            payload(&reader.file, &copy.image, copy.offsets[1])?
                .map(|_| ())
                .ok_or(Error::ReadbackMismatch)
        };
        include!("held_redo_bodies.inc")
    }

    pub(super) fn repair(&self, reader: &MemberReader) -> Result<usize, Error> {
        let mut n = 0;
        for copy in &self.kept {
            for (off, present) in copy.offsets.into_iter().zip(copy.present) {
                if present {
                    continue;
                }
                // Only a missing backup needs inline frames. Descriptor
                // repair itself never changes any arena frame.
                if off == copy.offsets[1] {
                    let bytes = arena(&reader.file, &copy.image)?.ok_or(Error::InvalidRoot)?;
                    if !bytes.is_empty() {
                        reader.file.write_all_at(&bytes, off + BLOCK)?;
                        reader.file.sync_all()?;
                        payload(&reader.file, &copy.image, off)?.ok_or(Error::InvalidRoot)?;
                    }
                }
                store_copy(&reader.file, off, &copy.image)?;
                n += 1;
            }
        }
        Ok(n)
    }
    pub(super) fn prepare(&self, reader: &MemberReader) -> Result<(), Error> {
        for copy in &self.kept {
            copy.restore(reader)?;
        }
        self.repair(reader)?;
        Ok(())
    }
}

fn retained_loss(fault: NonZeroU64, tip: NonZeroU64) -> bool {
    include!("redo_retained_loss.inc")
}

pub(super) fn scan(
    reader: &MemberReader,
    floor: u64,
    recovery_pin: Option<[u8; 32]>,
) -> Result<RetainedRoots, Error> {
    let mut copies = Vec::with_capacity(SLOTS as usize + 1);
    let backup = reader.layout.backup();
    let mut unreadable_header = None;
    let mut lost_seal = None;
    let mut body_error: Option<(NonZeroU64, io::Error)> = None;
    for slot in 0..SLOTS {
        let rel = slot_start(slot);
        let offsets = [rel, backup + rel];
        let mut read_header = |off| match read_copy_header(reader, rel, off) {
            Err(Error::Io(error))
                if recovery_pin.is_some()
                    && error.raw_os_error() == Some(libc::EIO)
                    && unreadable_header.is_none() =>
            {
                unreadable_header = Some((rel, error));
                Ok(None)
            }
            result => result,
        };
        let primary = read_header(offsets[0])?;
        let secondary = read_header(offsets[1])?;
        let same = match (&primary, &secondary) {
            (Some((a, x)), Some((b, y))) if a.root.stamp.generation == b.root.stamp.generation => {
                if x != y {
                    return Err(Error::AmbiguousRoots);
                }
                true
            }
            _ => false,
        };
        let mut unreadable = None;
        if let Some((record, image)) = secondary {
            let complete = if reader.replay_frames {
                match payload(&reader.file, &image, offsets[1]) {
                    Ok(bytes) => bytes.is_some(),
                    Err(Error::Io(error)) if same && error.raw_os_error() == Some(libc::EIO) => {
                        // The matching headers bind this fault to one exact
                        // generation. Try the arena before ranking the loss.
                        unreadable = Some(error);
                        false
                    }
                    Err(error) => return Err(error),
                }
            } else {
                true
            };
            if complete {
                copies.push(Copy { record, image, offsets, present: [same, true] });
                if same {
                    continue;
                }
            }
        }
        if let Some((record, image)) = primary {
            let complete = if reader.replay_frames {
                match arena(&reader.file, &image) {
                    Ok(bytes) => bytes.is_some(),
                    Err(Error::Io(error)) if same && error.raw_os_error() == Some(libc::EIO) => {
                        unreadable = Some(error);
                        false
                    }
                    Err(error) => return Err(error),
                }
            } else {
                true
            };
            if complete {
                copies.push(Copy {
                    record,
                    image,
                    offsets,
                    present: [true, false],
                });
                continue;
            }
            // A complete matching backup already continued above. The
            // primary header is attempted only after the backup package;
            // even alone it may be evidence of an acknowledged write.
            let fault = record.generation();
            if let Some(error) = unreadable {
                if body_error.as_ref().is_none_or(|(earlier, _)| fault > *earlier) {
                    body_error = Some((fault, error));
                }
            } else {
                lost_seal = lost_seal.max(Some(fault));
            }
        }
    }
    copies.sort_unstable_by_key(|c| c.record.root.stamp.generation);
    let Some(top) = copies.pop() else {
        if let Some((_, error)) = body_error {
            return Err(error.into());
        }
        return Err(if lost_seal.is_some() {
            Error::InvalidRoot
        } else {
            Error::NoPublishedRoot
        });
    };
    let tip = top.record;
    let generation = tip.root.stamp.generation;
    // Unlike a torn backup-only candidate, we cannot discard a primary seal
    // without risking rollback. Only the expired slot can be ignored; the
    // two recovered roots must still link below.
    if let Some((fault, error)) = body_error {
        if retained_loss(fault, generation) {
            return Err(error.into());
        }
    }
    if lost_seal.is_some_and(|lost| retained_loss(lost, generation)) {
        return Err(Error::InvalidRoot);
    }
    if let Some((rel, error)) = unreadable_header {
        // A complete lower root or a mate in another slot does not settle
        // the failed read. Selection must prove this exact caller-pinned tip.
        if top.offsets[0] != rel || Some(tip.root.stamp.digest) != recovery_pin {
            return Err(error.into());
        }
    }
    if generation.get() < floor {
        return Err(Error::RootBelowFloor);
    }
    let mut kept = vec![top];
    if generation.get() > 1 {
        let prior = copies.pop().ok_or(Error::AmbiguousRoots)?;
        prior.record.confirm_successor(tip)?;
        kept.push(prior);
    }
    let blank = RootPair {
        primary: RootCopy::Blank,
        backup: RootCopy::Blank,
    };
    let mut pairs = [blank; 2];
    let mut mirrors = [None; 2];
    let mut missing = 0;
    for c in &kept {
        let g = c.record.root.stamp.generation;
        let p = (g.get() % 2) as usize;
        let obs = |i: usize| {
            if c.present[i] {
                RootCopy::Valid(g)
            } else {
                RootCopy::Damaged
            }
        };
        pairs[p] = RootPair {
            primary: obs(0),
            backup: obs(1),
        };
        if c.present == [true, true] {
            mirrors[p] = Some(c.record);
        } else {
            missing += 1;
        }
    }
    Ok(RetainedRoots {
        repair_plan: Ok(missing),
        tip,
        mirrors,
        pairs,
        roots: kept.iter().rev().map(|c| c.record.root).collect(),
        redo: Some(Scan { kept }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalPool, LABEL_AREA_BYTES};
    use std::fs::{self, OpenOptions};

    #[test]
    fn maximum_block_write_is_bound_to_one_complete_redo() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [5; 16],
            member: [6; 16],
        };
        let vol = DatasetId([7; 16]);
        let mut pool = LocalPool::create_replayable(&path, id, 4 << 20).unwrap();
        let base = pool.create_volume(vol, 1 << 20).unwrap();
        drop(pool);
        let mut attached =
            crate::AttachedVolume::open(&path, id, vol, base.generation.get()).unwrap();
        let at = 96 << 10; // cross an indexed map page and use partial end frames
        let input = vec![0x1d; crate::AttachedVolume::MAX_IO_BYTES];
        attached.complete_block_write(at, &input).unwrap();
        drop(attached);
        let reader = MemberReader::open(&path, id).unwrap();
        let stamp = reader.recover_pool(0).unwrap().stamp();
        assert_eq!(stamp.generation.get(), base.generation.get() + 2);
        let rel = relative(stamp.generation);
        let mut header = [0; FRAME_BYTES];
        reader.file.read_exact_at(&mut header, rel).unwrap();
        assert!(
            rows(&header).len() > 28,
            "large edit used individual frame barriers"
        );
        let data = payload(&reader.file, &header, reader.layout.backup() + rel)
            .unwrap()
            .unwrap();
        assert_eq!(data.len(), rows(&header).len() * FRAME_BYTES);
        assert_eq!(
            reader
                .recover_pool(stamp.generation.get())
                .unwrap()
                .read_volume(vol, at, input.len())
                .unwrap(),
            input
        );
    }

    #[test]
    fn a_sparse_mixed_checkpoint_leaves_untouched_index_pages_in_place() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [5; 16],
            member: [6; 16],
        };
        let vol = DatasetId([7; 16]);
        let mut pool = LocalPool::create_replayable(&path, id, 4 << 20).unwrap();
        pool.create_volume(vol, 16 << 20).unwrap();
        // One small resident extent per page. The wide write is far from the
        // pending intent, and a bounding interval would spend more than the
        // complete redo batch just on unchanged leaves and directory pages.
        for i in 1..=57 {
            pool.write_volume(vol, i << 17, &[0x59; 4096]).unwrap();
        }
        drop(pool);
        let mut v = crate::AttachedVolume::open(&path, id, vol, 0).unwrap();
        let base = v.flush().unwrap();
        let pending = [0x62; 4096];
        let wide = [0x73; 8192];
        let tail = 15 << 20;
        v.complete_block_write(0, &pending).unwrap();
        v.complete_block_write(tail, &wide).unwrap();
        let committed = v.flush().unwrap();
        assert_eq!(committed.generation.get(), base.generation.get() + 1);
        assert_eq!(v.read(0, 4096).unwrap(), pending);
        assert_eq!(v.read(tail, 8192).unwrap(), wide);
        drop(v);
        let reader = MemberReader::open(&path, id).unwrap();
        let rel = relative(committed.generation);
        let mut header = [0; FRAME_BYTES];
        reader.file.read_exact_at(&mut header, rel).unwrap();
        assert!((1..=16).contains(&rows(&header).len()));
        let view = reader.recover_pool(committed.generation.get()).unwrap();
        assert_eq!(view.stamp(), committed);
        assert_eq!(view.read_volume(vol, 0, 4096).unwrap(), pending);
        assert_eq!(view.read_volume(vol, tail, 8192).unwrap(), wide);
        for i in 1..=57 {
            assert_eq!(view.read_volume(vol, i << 17, 4096).unwrap(), [0x59; 4096]);
        }
    }

    #[test]
    fn interrupted_batch_never_replaces_the_prior_root_with_partial_data() {
        let t = tempfile::tempdir().unwrap();
        let source = t.path().join("member");
        let id = MemberIdentity {
            pool: [19; 16],
            member: [20; 16],
        };
        let volume = DatasetId([21; 16]);
        let size = 2 * LABEL_AREA_BYTES + 128 * BLOCK;
        let g = |bytes: &Sector| u64::from_le_bytes(bytes[56..64].try_into().unwrap());
        let mut pool = LocalPool::create_replayable(&source, id, size).unwrap();
        pool.create_volume(volume, 8192).unwrap();
        // Wrap the window, so untouched slots contain real older descriptors.
        for b in 20..26 {
            pool.write_volume(volume, 0, &[b; 4096]).unwrap();
        }
        let previous = pool.write_volume(volume, 0, &[35; 4096]).unwrap();
        let stable = fs::read(&source).unwrap();
        let attempt = pool.write_volume(volume, 0, &[41; 4096]).unwrap();
        let final_image = fs::read(&source).unwrap();
        pool.write_volume(volume, 0, &[44; 4096]).unwrap();
        let latest = pool.write_volume(volume, 0, &[47; 4096]).unwrap();
        drop(pool);
        let rel = relative(attempt.generation);
        let backup = size - LABEL_AREA_BYTES + rel;
        let sector = |off: u64| -> &[u8] { &final_image[off as usize..(off + BLOCK) as usize] };
        let redo: &Sector = sector(rel).try_into().unwrap();
        assert_eq!(g(redo), attempt.generation.get());
        assert_eq!(sector(backup), redo);
        let count = rows(&redo).len();
        assert!(count >= 4);
        let rows: Vec<_> = rows(redo).map(|(offset, _)| offset).collect();

        let full = (1 << count) - 1;
        let cuts = [(false, 0), (true, 0), (true, full), (false, full)];
        // Every arena subset, combined with old, incomplete, and complete
        // copies. Either complete record alone supplies the whole candidate.
        for (case, ((header_a, _), (header_b, mask_b))) in cuts
            .into_iter()
            .flat_map(|a| cuts.into_iter().map(move |b| (a, b)))
            .enumerate()
        {
            for arena in 0..=full {
                let path = t.path().join(format!("cut-{case}-{arena}"));
                fs::write(&path, &stable).unwrap();
                let file = OpenOptions::new().write(true).open(&path).unwrap();
                for (off, (keep, mask)) in [(rel, (header_a, 0)), (backup, (header_b, mask_b))] {
                    if keep {
                        file.write_all_at(sector(off), off).unwrap();
                    }
                    for i in 0..count {
                        if mask & (1 << i) != 0 {
                            let pos = off + (i + 1) as u64 * BLOCK;
                            file.write_all_at(sector(pos), pos).unwrap();
                        }
                    }
                }
                for (i, off) in rows.iter().copied().enumerate() {
                    if arena & (1 << i) != 0 {
                        file.write_all_at(sector(off), off).unwrap();
                    }
                }
                file.sync_all().unwrap();
                drop(file);
                let installed = (header_a && arena == full) || (header_b && mask_b == full);
                let reader = MemberReader::open(&path, id).unwrap();
                if header_a && !installed {
                    // This cut is indistinguishable from loss after a
                    // successful receipt; neither may roll back silently.
                    assert!(matches!(reader.recover_pool(0), Err(Error::InvalidRoot)));
                    drop(reader);
                    let before = fs::read(&path).unwrap();
                    assert!(matches!(LocalPool::import(&path, id, 0), Err(Error::InvalidRoot)));
                    assert!(fs::read(&path).unwrap() == before);
                    fs::remove_file(path).unwrap();
                    continue;
                }
                let view = reader.recover_pool(previous.generation.get()).unwrap();
                assert_eq!(
                    view.stamp(),
                    if installed { attempt } else { previous },
                    "{case}/{arena}"
                );
                assert_eq!(
                    view.read_volume(volume, 0, 4096).unwrap(),
                    [if installed { 41 } else { 35 }; 4096]
                );
                drop(view);
                if !installed {
                    assert!(matches!(
                        reader.recover_pool(attempt.generation.get()),
                        Err(Error::RootBelowFloor)
                    ));
                }
                drop(reader);
                if arena == 0 {
                    let mut next = LocalPool::import(&path, id, previous.generation.get()).unwrap();
                    let written = next.write_volume(volume, 4096, &[45; 4096]).unwrap();
                    drop(next);
                    let reopened = MemberReader::open(&path, id).unwrap();
                    let view = reopened.recover_pool(written.generation.get()).unwrap();
                    assert_eq!(view.stamp(), written);
                    assert_eq!(view.read_volume(volume, 4096, 4096).unwrap(), [45; 4096]);
                }
                fs::remove_file(path).unwrap();
            }
        }
        // A later pair of complete linked roots no longer depends on the
        // expired seal. The old arena data need not be recovered just to
        // interpret the bodies in this now unselected third slot.
        let expired = t.path().join("expired-body-loss");
        fs::copy(&source, &expired).unwrap();
        assert_eq!(latest.generation.get(), attempt.generation.get() + 2);
        let raw = OpenOptions::new().write(true).open(&expired).unwrap();
        let obsolete = rows[0];
        for at in [obsolete, backup + BLOCK] {
            raw.write_all_at(&[0; FRAME_BYTES], at).unwrap();
        }
        raw.sync_all().unwrap();
        let reader = MemberReader::open(&expired, id).unwrap();
        let view = reader.recover_pool(0).unwrap();
        assert_eq!(view.stamp(), latest);
        assert_eq!(view.read_volume(volume, 0, 4096).unwrap(), [47; 4096]);

        // The entire arena batch may be lost with an intact backup; after
        // both copies are lost a known generation floor forbids fallback.
        let multi = t.path().join("ack-double-damage");
        fs::write(&multi, &final_image).unwrap();
        let file = OpenOptions::new().write(true).open(&multi).unwrap();
        for target in &rows {
            file.write_all_at(&[0; FRAME_BYTES], *target).unwrap();
        }
        file.write_all_at(&[0; FRAME_BYTES], rel).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let r = MemberReader::open(&multi, id).unwrap();
        let view = r.recover_pool(0).unwrap();
        assert_eq!(view.stamp(), attempt);
        assert_eq!(view.read_volume(volume, 0, 4096).unwrap(), [41; 4096]);
        drop(view);
        drop(r);
        let file = OpenOptions::new().write(true).open(&multi).unwrap();
        file.write_all_at(&[0; FRAME_BYTES], backup + BLOCK)
            .unwrap();
        file.sync_all().unwrap();
        drop(file);
        assert!(matches!(
            MemberReader::open(&multi, id)
                .unwrap()
                .recover_pool(attempt.generation.get()),
            Err(Error::RootBelowFloor)
        ));
        for target in rows {
            let path = t.path().join(format!("ack-damage-{target}"));
            fs::write(&path, &final_image).unwrap();
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            let pos = target + BLOCK - 1;
            file.write_all_at(&[final_image[pos as usize] ^ 0x80], pos)
                .unwrap();
            file.sync_all().unwrap();
            drop(file);
            let damaged = fs::read(&path).unwrap();
            let reader = MemberReader::open(&path, id).unwrap();
            let view = reader.recover_pool(0).unwrap();
            assert_eq!(view.stamp(), attempt);
            assert_eq!(view.read_volume(volume, 0, 4096).unwrap(), [41; 4096]);
            assert_eq!(fs::read(&path).unwrap(), damaged);
            drop(view);
            drop(reader);
            // A descriptor-only repair is not permission to repair arena data.
            assert_eq!(
                LocalPool::repair_root_copies(&path, id, attempt.digest)
                    .unwrap()
                    .1,
                0
            );
            assert_eq!(fs::read(&path).unwrap(), damaged);
            let mut writer = LocalPool::import(&path, id, attempt.generation.get()).unwrap();
            assert_eq!(
                fs::read(&path).unwrap()[pos as usize],
                final_image[pos as usize]
            );
            let committed = writer.write_volume(volume, 4096, &[42; 4096]).unwrap();
            drop(writer);
            let reader = MemberReader::open(&path, id).unwrap();
            let view = reader.recover_pool(committed.generation.get()).unwrap();
            assert_eq!(
                view.read_volume(volume, 0, 8192).unwrap(),
                [[41; 4096], [42; 4096]].concat()
            );
        }
    }
}
