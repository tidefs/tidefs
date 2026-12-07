// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Root redo window in the reserved label areas of replayable members. The
//! old layout is never modified. The logical stamp is the ordinary root hash;
//! the outer seal binds it to every frame written by the same barrier.
use super::*;
use std::io;

const SLOTS: u64 = 4;
const START: usize = REF_START + 3 * REF_BYTES;
const END: usize = START + 8 + 16 * 40;
const _: () = assert!((3 + SLOTS) * BLOCK <= super::super::LABEL_AREA_BYTES);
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
    pub(crate) fn bind(&self, frames: &[(u64, [u8; 32])]) -> Encoded {
        assert!(frames.len() <= 16);
        let mut bytes = self.bytes;
        bytes[START] = frames.len() as u8;
        for (row, (offset, hash)) in bytes[START + 8..END].chunks_exact_mut(40).zip(frames) {
            row[..8].copy_from_slice(&offset.to_le_bytes());
            row[8..].copy_from_slice(hash);
        }
        sign(&mut bytes);
        Encoded {
            bytes,
            rel: relative(self.stamp().generation),
        }
    }
    pub(super) fn write(
        &self,
        reader: &MemberReader,
        frames: &[(u64, [u8; 32])],
    ) -> Result<(), Error> {
        Ok(self
            .bind(frames)
            .write(&reader.file, reader.layout.backup())?)
    }
}

pub(crate) struct Encoded {
    bytes: Sector,
    rel: u64,
}
impl Encoded {
    pub(crate) fn write(&self, file: &File, backup: u64) -> io::Result<()> {
        for offset in [backup + self.rel, self.rel] {
            file.write_all_at(&self.bytes, offset)?;
        }
        file.sync_all()?;
        let mut check = [0; FRAME_BYTES];
        for offset in [backup + self.rel, self.rel] {
            file.read_exact_at(&mut check, offset)?;
            if check != self.bytes {
                return Err(io::Error::other("root redo seal readback mismatch"));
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
impl Copy {
    fn complete(&self, reader: &MemberReader) -> Result<bool, Error> {
        let n = usize::from(self.image[START]);
        let mut seen = [0; FRAME_BYTES];
        for row in self.image[START + 8..START + 8 + n * 40].chunks_exact(40) {
            reader.file.read_exact_at(&mut seen, le_u64(row, 0))?;
            if blake3::hash(&seen).as_bytes() != &row[8..] {
                return Ok(false);
            }
        }
        Ok(true)
    }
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
        || bytes[START + 8 + n * 40..CHECKSUM].iter().any(|b| *b != 0)
    {
        return Err(Error::InvalidRoot);
    }
    let rows = &bytes[START + 8..START + 8 + n * 40];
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
    unsettled: Option<[u64; 2]>,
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
        self.repair(reader)?;
        // Before reusing a revision, erase an abandoned seal on both sides.
        // A crash here cannot affect either of the two retained roots.
        if let Some(offsets) = self.unsettled {
            for off in offsets {
                store_copy(&reader.file, off, &[0; FRAME_BYTES])?;
            }
        }
        Ok(())
    }
}

pub(super) fn scan(reader: &MemberReader, floor: u64) -> Result<RetainedRoots, Error> {
    let mut copies: Vec<Copy> = Vec::with_capacity(8);
    for slot in 0..SLOTS {
        let rel = (3 + slot) * BLOCK;
        let offsets = [rel, reader.layout.backup() + rel];
        for (i, off) in offsets.into_iter().enumerate() {
            let mut image = [0; FRAME_BYTES];
            reader.file.read_exact_at(&mut image, off)?;
            let Some(record) = decode_copy(&image, reader, rel)? else {
                continue;
            };
            let g = record.root.stamp.generation;
            if let Some(other) = copies
                .iter_mut()
                .find(|c| c.record.root.stamp.generation == g)
            {
                if other.image != image {
                    return Err(Error::AmbiguousRoots);
                }
                other.present[i] = true;
            } else {
                let mut present = [false; 2];
                present[i] = true;
                copies.push(Copy {
                    record,
                    image,
                    offsets,
                    present,
                });
            }
        }
    }
    copies.sort_unstable_by_key(|c| c.record.root.stamp.generation);
    let mut top = copies.pop().ok_or(Error::NoPublishedRoot)?;
    let unsettled = if top.complete(reader)? {
        None
    } else {
        let pending = top;
        top = copies.pop().ok_or(Error::NoPublishedRoot)?;
        top.record.confirm_successor(pending.record)?;
        if !top.complete(reader)? {
            return Err(Error::InvalidRoot);
        }
        Some(pending.offsets)
    };
    let tip = top.record;
    let generation = tip.root.stamp.generation;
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
        redo: Some(Scan { kept, unsettled }),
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
        let rows: Vec<_> = (0..count)
            .map(|i| le_u64(redo, START + 8 + i * 40))
            .collect();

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
            let installed = copies.contains(&2) && mask == (1 << count) - 1;
            let reader = MemberReader::open(&path, id).unwrap();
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
            if case == 8 && (mask == 0 || installed) {
                // Repair or erase the redo before an imported writer spends
                // another generation, then check exact bytes on cold reopen.
                let mut next = LocalPool::import(&path, id, previous.generation.get()).unwrap();
                let written = next.write_volume(volume, 4096, &[45; 4096]).unwrap();
                drop(next);
                let reopened = MemberReader::open(&path, id).unwrap();
                let view = reopened.recover_pool(written.generation.get()).unwrap();
                assert_eq!(view.stamp(), written);
                assert_eq!(view.read_volume(volume, 4096, 4096).unwrap(), [45; 4096]);
            }
        }
    }
}
