// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Root redo window in the reserved label areas of replayable members. The
//! old layout is never modified. The logical stamp is the ordinary root hash;
//! the outer seal binds it to every frame written by the same barrier.
//! Each side also stores one XOR sector for the complete batch. A damaged
//! arena sector is recoverable while this record is retained, independently
//! of either seal/parity side. A valid descriptor with an incomplete batch
//! is ambiguous: an interrupted publication can have the same image as
//! damage to acknowledged data. Refuse it instead of serving older bytes.
use super::*;
use std::io;

const SLOTS: u64 = 4;
const WINDOW_BYTES: usize = SLOTS as usize * 2 * FRAME_BYTES;
const START_BLOCK: u64 = 3;
const START: usize = REF_START + 3 * REF_BYTES;
const ROWS: usize = START + 40;
const END: usize = ROWS + 16 * 40;
const _: () = assert!(START_BLOCK * BLOCK + WINDOW_BYTES as u64 <= super::super::LABEL_AREA_BYTES);
const _: () = assert!(END < CHECKSUM);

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
    pub(crate) fn bind(&self, frames: &[(u64, [u8; 32])], parity: Sector) -> Encoded {
        assert!(frames.len() <= 16);
        let mut bytes = self.bytes;
        bytes[START] = frames.len() as u8;
        if !frames.is_empty() {
            bytes[START + 8..ROWS].copy_from_slice(blake3::hash(&parity).as_bytes());
        }
        for (row, (offset, hash)) in bytes[ROWS..END].chunks_exact_mut(40).zip(frames) {
            row[..8].copy_from_slice(&offset.to_le_bytes());
            row[8..].copy_from_slice(hash);
        }
        sign(&mut bytes);
        let mut pair = [0; 2 * FRAME_BYTES];
        pair[..FRAME_BYTES].copy_from_slice(&bytes);
        pair[FRAME_BYTES..].copy_from_slice(&parity);
        Encoded {
            pair,
            len: FRAME_BYTES * (1 + usize::from(!frames.is_empty())),
            rel: relative(self.stamp().generation),
        }
    }
    pub(super) fn write(&self, reader: &MemberReader) -> Result<(), Error> {
        Ok(self
            .bind(&[], [0; FRAME_BYTES])
            .write(&reader.file, reader.layout.backup())?)
    }
}

pub(crate) struct Encoded {
    pair: [u8; 2 * FRAME_BYTES],
    len: usize,
    rel: u64,
}
impl Encoded {
    pub(crate) fn write(&self, file: &File, backup: u64) -> io::Result<()> {
        let pair = &self.pair[..self.len];
        let offsets = [backup + self.rel, self.rel];
        for offset in offsets {
            file.write_all_at(pair, offset)?;
        }
        // A replayable member's name and size were made durable at create.
        // Flush the written bytes and the extent metadata needed to read them.
        #[cfg(target_os = "linux")]
        file.sync_data()?;
        #[cfg(not(target_os = "linux"))]
        file.sync_all()?;
        let mut check = [0; 2 * FRAME_BYTES];
        for offset in offsets {
            file.read_exact_at(&mut check[..self.len], offset)?;
            if check[..self.len] != *pair {
                return Err(io::Error::other("root redo readback mismatch"));
            }
        }
        Ok(())
    }
}
fn sign(bytes: &mut Sector) {
    let hash = blake3::hash(&bytes[..CHECKSUM]);
    bytes[CHECKSUM..].copy_from_slice(hash.as_bytes());
}
fn relative(g: NonZeroU64) -> u64 {
    include!("redo_offset.inc")
}

struct Copy {
    record: Record,
    image: Sector,
    offsets: [u64; 2],
    present: [bool; 2],
}
pub(crate) fn xor(dst: &mut Sector, src: &Sector) {
    for (a, b) in dst.iter_mut().zip(src) {
        *a ^= *b;
    }
}

struct RepairFrame {
    at: u64,
    bytes: Sector,
}
impl Copy {
    fn rows(&self) -> impl Iterator<Item = (u64, &[u8])> {
        let count = usize::from(self.image[START]);
        self.image[ROWS..ROWS + count * 40]
            .chunks_exact(40)
            .map(|row| (le_u64(row, 0), &row[8..]))
    }
    fn parity(&self, reader: &MemberReader) -> Result<Option<Sector>, Error> {
        let mut bytes = [0; FRAME_BYTES];
        for off in self.offsets.map(|v| v + BLOCK) {
            reader.file.read_exact_at(&mut bytes, off)?;
            if blake3::hash(&bytes).as_bytes() == &self.image[START + 8..ROWS] {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }
    // No preread of parity on the normal read/write path. An incomplete
    // write can only become visible when all its exact bytes are available.
    fn verify(&self, reader: &MemberReader) -> Result<Option<Option<RepairFrame>>, Error> {
        let mut seen = [0; FRAME_BYTES];
        for (at, digest) in self.rows() {
            reader.file.read_exact_at(&mut seen, at)?;
            if blake3::hash(&seen).as_bytes() != digest {
                return Ok(self.reconstruct(reader, at, digest)?.map(Some));
            }
        }
        Ok(Some(None))
    }
    fn repair_parity(&self, reader: &MemberReader) -> Result<(), Error> {
        if self.image[START] == 0 {
            return Ok(());
        }
        let mut parity = [0; FRAME_BYTES];
        let mut bytes = [0; FRAME_BYTES];
        for (off, digest) in self.rows() {
            reader.file.read_exact_at(&mut bytes, off)?;
            if blake3::hash(&bytes).as_bytes() != digest {
                return Err(Error::ReadbackMismatch);
            }
            xor(&mut parity, &bytes);
        }
        if blake3::hash(&parity).as_bytes() != &self.image[START + 8..ROWS] {
            return Err(Error::ReadbackMismatch);
        }
        for off in self.offsets.map(|v| v + BLOCK) {
            reader.file.read_exact_at(&mut bytes, off)?;
            if bytes != parity {
                store_copy(&reader.file, off, &parity)?;
            }
        }
        Ok(())
    }
    fn reconstruct(
        &self,
        reader: &MemberReader,
        target: u64,
        digest: &[u8],
    ) -> Result<Option<RepairFrame>, Error> {
        let Some(mut bytes) = self.parity(reader)? else {
            return Ok(None);
        };
        let mut seen = [0; FRAME_BYTES];
        for (at, expected) in self.rows().filter(|(at, _)| *at != target) {
            reader.file.read_exact_at(&mut seen, at)?;
            if blake3::hash(&seen).as_bytes() != expected {
                return Ok(None);
            }
            xor(&mut bytes, &seen);
        }
        Ok(
            (blake3::hash(&bytes).as_bytes() == digest)
                .then_some(RepairFrame { at: target, bytes }),
        )
    }
}

pub(crate) fn read_repair(
    reader: &MemberReader,
    placement: &FramePlacement,
) -> Result<Option<Sector>, Error> {
    if reader.layout.format != crate::MemberFormat::Replayable {
        return Ok(None);
    }
    let generation = placement.allocation_generation;
    let rel = relative(generation);
    let offsets = [rel, reader.layout.backup() + rel];
    let mut image = [0; FRAME_BYTES];
    let mut record = None;
    for off in offsets {
        let mut candidate = [0; FRAME_BYTES];
        reader.file.read_exact_at(&mut candidate, off)?;
        if let Some(found) = decode_copy(&candidate, reader, rel)? {
            if found.root.stamp.generation != generation {
                continue;
            }
            if record.is_some() && candidate != image {
                return Err(Error::AmbiguousRoots);
            }
            record = Some(found);
            image = candidate;
        }
    }
    let Some(record) = record else {
        return Ok(None);
    };
    let copy = Copy {
        record,
        image,
        offsets,
        present: [false; 2],
    };
    if !copy
        .rows()
        .any(|(at, hash)| at == placement.offset && hash == placement.frame.digest)
    {
        return Ok(None);
    }
    Ok(copy
        .reconstruct(reader, placement.offset, &placement.frame.digest)?
        .map(|r| r.bytes))
}

fn decode_copy(
    bytes: &Sector,
    reader: &MemberReader,
    offset: u64,
) -> Result<Option<Record>, Error> {
    if bytes.iter().all(|b| *b == 0)
        || blake3::hash(&bytes[..CHECKSUM]).as_bytes() != &bytes[CHECKSUM..]
    {
        return Ok(None);
    }
    let n = usize::from(bytes[START]);
    if n > 16
        || bytes[START + 1..START + 8].iter().any(|b| *b != 0)
        || bytes[ROWS + n * 40..CHECKSUM].iter().any(|b| *b != 0)
    {
        return Err(Error::InvalidRoot);
    }
    if n == 0 && bytes[START + 8..ROWS].iter().any(|b| *b != 0) {
        return Err(Error::InvalidRoot);
    }
    let rows = &bytes[ROWS..ROWS + n * 40];
    for (i, row) in rows.chunks_exact(40).enumerate() {
        let off = le_u64(row, 0);
        if !reader.layout.contains_frame(off)
            || rows[..i * 40].chunks_exact(40).any(|p| le_u64(p, 0) == off)
        {
            return Err(Error::InvalidRoot);
        }
    }
    let mut body = *bytes;
    body[START..END].fill(0);
    sign(&mut body);
    let generation = NonZeroU64::new(le_u64(&body, 56)).ok_or(Error::InvalidRoot)?;
    if relative(generation) != offset {
        return Err(Error::InvalidRoot);
    }
    match decode(&body, reader.identity, reader.layout, generation.get() % 2)? {
        Slot::Valid(r) => Ok(Some(r)),
        _ => Err(Error::InvalidRoot),
    }
}

pub(super) struct Scan {
    /// Youngest complete redo and its predecessor. Two older slots ensure
    /// neither of these copies is overwritten by the next commit attempt.
    kept: Vec<Copy>,
    frames: Vec<RepairFrame>,
}
impl Scan {
    pub(super) fn repair(&self, reader: &MemberReader) -> Result<usize, Error> {
        let mut n = 0;
        for copy in &self.kept {
            for (off, present) in copy.offsets.into_iter().zip(copy.present) {
                if !present {
                    store_copy(&reader.file, off, &copy.image)?;
                    n += 1;
                }
            }
        }
        Ok(n)
    }
    pub(super) fn prepare(&self, reader: &MemberReader) -> Result<(), Error> {
        // A shared reader uses exact parity without modifying the member.
        // Exclusive takeover repairs data before consuming the old witnesses.
        for r in &self.frames {
            store_copy(&reader.file, r.at, &r.bytes)?;
        }
        for copy in &self.kept {
            copy.repair_parity(reader)?;
        }
        self.repair(reader)?;
        Ok(())
    }
}

pub(super) fn scan(reader: &MemberReader, floor: u64) -> Result<RetainedRoots, Error> {
    let mut copies = Vec::with_capacity(SLOTS as usize + 1);
    let mut front = [0; WINDOW_BYTES];
    let mut back = [0; WINDOW_BYTES];
    let start = START_BLOCK * BLOCK;
    let backup = reader.layout.backup();
    reader.file.read_exact_at(&mut front, start)?;
    reader.file.read_exact_at(&mut back, backup + start)?;
    for (slot, (left, right)) in front
        .chunks_exact(2 * FRAME_BYTES)
        .zip(back.chunks_exact(2 * FRAME_BYTES))
        .enumerate()
    {
        let rel = start + slot as u64 * 2 * BLOCK;
        let primary: &Sector = left[..FRAME_BYTES].try_into().unwrap();
        let secondary: &Sector = right[..FRAME_BYTES].try_into().unwrap();
        let first = decode_copy(primary, reader, rel)?;
        let second = if primary == secondary {
            first
        } else {
            decode_copy(secondary, reader, rel)?
        };
        if let (Some(a), Some(b)) = (first, second) {
            if a.root.stamp.generation == b.root.stamp.generation && primary != secondary {
                return Err(Error::AmbiguousRoots);
            }
        }
        let offsets = [rel, backup + rel];
        if let Some(record) = first {
            copies.push(Copy {
                record,
                image: *primary,
                offsets,
                present: [true, primary == secondary],
            });
        }
        if let Some(record) = second.filter(|_| primary != secondary) {
            copies.push(Copy {
                record,
                image: *secondary,
                offsets,
                present: [false, true],
            });
        }
    }
    copies.sort_unstable_by_key(|c| c.record.root.stamp.generation);
    let top = copies.pop().ok_or(Error::NoPublishedRoot)?;
    let tip = top.record;
    let generation = tip.root.stamp.generation;
    if generation.get() < floor {
        return Err(Error::RootBelowFloor);
    }
    let mut frames = Vec::new();
    if reader.replay_frames {
        frames.extend(top.verify(reader)?.ok_or(Error::InvalidRoot)?);
    }
    let mut kept = vec![top];
    if generation.get() > 1 {
        let prior = copies.pop().ok_or(Error::AmbiguousRoots)?;
        prior.record.confirm_successor(tip)?;
        // A successor cannot have reused a predecessor's physical frames.
        if reader.replay_frames {
            frames.extend(prior.verify(reader)?.ok_or(Error::InvalidRoot)?);
        }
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
        redo: Some(Scan { kept, frames }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalPool, LABEL_AREA_BYTES};
    use std::fs::{self, OpenOptions};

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
        drop(pool);
        let rel = relative(attempt.generation);
        let backup = size - LABEL_AREA_BYTES + rel;
        let sector = |off: u64| -> &[u8] { &final_image[off as usize..(off + BLOCK) as usize] };
        let redo: &Sector = sector(rel).try_into().unwrap();
        assert_eq!(g(redo), attempt.generation.get());
        assert_eq!(sector(backup), redo);
        let count = usize::from(redo[START]);
        assert!(count >= 4);
        let rows: Vec<_> = (0..count).map(|i| le_u64(redo, ROWS + i * 40)).collect();

        // For each independently old, torn or new seal, let each whole frame
        // reach media independently.
        for (case, mask) in (0..9).flat_map(|case| (0..1 << count).map(move |mask| (case, mask))) {
            let path = t.path().join(format!("cut-{case}-{mask}"));
            fs::write(&path, &stable).unwrap();
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            let copies = [case % 3, case / 3];
            for (off, state) in [rel, backup].into_iter().zip(copies) {
                match state {
                    0 => (),
                    1 => file
                        .write_all_at(&sector(off)[..BLOCK as usize / 2], off)
                        .unwrap(),
                    _ => file.write_all_at(sector(off), off).unwrap(),
                }
            }
            for (i, off) in rows.iter().copied().enumerate() {
                if mask & (1 << i) != 0 {
                    file.write_all_at(sector(off), off).unwrap();
                }
            }
            file.sync_all().unwrap();
            drop(file);
            let complete = mask == (1 << count) - 1;
            let reader = MemberReader::open(&path, id).unwrap();
            // An authentic new seal with an unrecoverable batch could also
            // be a damaged acknowledged transaction. Never roll it back.
            if copies.contains(&2) && !complete {
                assert!(
                    matches!(reader.recover_pool(0), Err(Error::InvalidRoot)),
                    "{case}/{mask}"
                );
                drop(reader);
                let unchanged = fs::read(&path).unwrap();
                assert!(matches!(
                    LocalPool::import(&path, id, 0),
                    Err(Error::InvalidRoot)
                ));
                assert_eq!(fs::read(&path).unwrap(), unchanged);
                continue;
            }
            let installed = copies.contains(&2);
            let view = reader.recover_pool(previous.generation.get()).unwrap();
            assert_eq!(
                view.stamp(),
                if installed { attempt } else { previous },
                "{case}/{mask}"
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
            if (case == 0 && mask == 0) || (case == 8 && installed) {
                // A new writer can continue from either complete state.
                let mut next = LocalPool::import(&path, id, previous.generation.get()).unwrap();
                let written = next.write_volume(volume, 4096, &[45; 4096]).unwrap();
                drop(next);
                let reopened = MemberReader::open(&path, id).unwrap();
                let view = reopened.recover_pool(written.generation.get()).unwrap();
                assert_eq!(view.stamp(), written);
                assert_eq!(view.read_volume(volume, 4096, 4096).unwrap(), [45; 4096]);
            }
        }
        // Recreate a post-acknowledgment single-sector fault at each arena
        // location in the exact batch. Open shared without writing, then
        // take exclusive custody, repair and commit through the same owner.
        let multi = t.path().join("ack-double-damage");
        fs::write(&multi, &final_image).unwrap();
        let file = OpenOptions::new().write(true).open(&multi).unwrap();
        for target in rows.iter().take(2) {
            let pos = target + BLOCK - 1;
            file.write_all_at(&[final_image[pos as usize] ^ 0x80], pos)
                .unwrap();
        }
        file.sync_all().unwrap();
        drop(file);
        assert!(matches!(
            MemberReader::open(&multi, id).unwrap().recover_pool(0),
            Err(Error::InvalidRoot)
        ));
        assert!(matches!(
            LocalPool::import(&multi, id, 0),
            Err(Error::InvalidRoot)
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
