// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Independent root slots in the reserved label areas of replayable members.
//! Every reachable frame is stable before either descriptor is written. The
//! next descriptor never overwrites either of the two retained generations.
use super::*;

const SLOTS: u64 = 4;
const _: () = assert!((3 + SLOTS) * BLOCK <= super::super::LABEL_AREA_BYTES);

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
    pub(super) fn write(&self, reader: &MemberReader) -> Result<(), Error> {
        let generation = self.stamp().generation;
        let rel = relative(generation);
        let offsets = [reader.layout.backup() + rel, rel];
        let file = &reader.file;
        for (i, off) in offsets.into_iter().enumerate() {
            file.write_all_at(&self.bytes, off)
                .map_err(|e| Error::RootCopyUnconfirmed {
                    generation,
                    backup: i == 0,
                    cause: Box::new(e.into()),
                })?;
        }
        file.sync_all()?;
        let mut check = [0; FRAME_BYTES];
        for off in offsets {
            file.read_exact_at(&mut check, off)?;
            if check != self.bytes {
                return Err(Error::RootReadback { offset: off });
            }
        }
        Ok(())
    }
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
fn decode_copy(
    bytes: &Sector,
    reader: &MemberReader,
    offset: u64,
) -> Result<Option<Record>, Error> {
    let generation = le_u64(bytes, 56);
    match decode(bytes, reader.identity, reader.layout, generation % 2)? {
        Slot::Valid(r) if relative(r.root.stamp.generation) == offset => Ok(Some(r)),
        Slot::Valid(_) => Err(Error::InvalidRoot),
        Slot::Blank | Slot::Damaged => Ok(None),
    }
}

pub(super) struct Scan {
    /// Tip and predecessor, untouched by the next commit attempt.
    kept: Vec<Copy>,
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
    let top = copies.pop().ok_or(Error::NoPublishedRoot)?;
    // Do not mistake later corruption for a crash during publication. If a
    // descriptor is valid, graph verification must either admit it or fail.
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
        redo: Some(Scan { kept }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalPool, LABEL_AREA_BYTES};
    use std::fs::{self, OpenOptions};

    #[test]
    fn root_rotation_cuts_preserve_data_and_do_not_hide_acknowledged_corruption() {
        let t = tempfile::tempdir().unwrap();
        let source = t.path().join("member");
        let id = MemberIdentity {
            pool: [19; 16],
            member: [20; 16],
        };
        let volume = DatasetId([21; 16]);
        let size = 2 * LABEL_AREA_BYTES + 128 * BLOCK;
        let mut pool = LocalPool::create_replayable(&source, id, size).unwrap();
        pool.create_volume(volume, 8192).unwrap();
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
        let sector = |off: u64| &final_image[off as usize..(off + BLOCK) as usize];
        assert_eq!(sector(backup), sector(rel));
        assert_eq!(le_u64(sector(rel), 56), attempt.generation.get());

        for case in 0..9 {
            let path = t.path().join(format!("cut-{case}"));
            fs::write(&path, &final_image).unwrap();
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            let copies = [case % 3, case / 3];
            for (off, state) in [rel, backup].into_iter().zip(copies) {
                let a = off as usize;
                file.write_all_at(&stable[a..a + BLOCK as usize], off)
                    .unwrap();
                let prefix = [0, BLOCK as usize / 2, BLOCK as usize][state];
                file.write_all_at(&sector(off)[..prefix], off).unwrap();
            }
            file.sync_all().unwrap();
            drop(file);
            let published = copies.contains(&2);
            let expected = if published { attempt } else { previous };
            let reader = MemberReader::open(&path, id).unwrap();
            let view = reader.recover_pool(previous.generation.get()).unwrap();
            assert_eq!(view.stamp(), expected, "{case}");
            assert_eq!(
                view.read_volume(volume, 0, 4096).unwrap(),
                [if published { 41 } else { 35 }; 4096]
            );
            drop(view);
            drop(reader);
            let mut next = LocalPool::import(&path, id, expected.generation.get()).unwrap();
            let written = next.write_volume(volume, 4096, &[45; 4096]).unwrap();
            drop(next);
            let reopened = MemberReader::open(&path, id).unwrap();
            let view = reopened.recover_pool(written.generation.get()).unwrap();
            assert_eq!(view.stamp(), written);
            assert_eq!(view.read_volume(volume, 4096, 4096).unwrap(), [45; 4096]);
        }

        // The real acknowledged root (both valid copies) names this data.
        // Corrupt it after the acknowledgment, not a seal or old generation.
        let first = stable[crate::LABEL_AREA_BYTES as usize..]
            .chunks_exact(BLOCK as usize)
            .zip(final_image[crate::LABEL_AREA_BYTES as usize..].chunks_exact(BLOCK as usize))
            .position(|(before, after)| before != after)
            .unwrap() as u64;
        let target = crate::LABEL_AREA_BYTES + BLOCK * (first + 1) - 1;
        let file = OpenOptions::new().write(true).open(&source).unwrap();
        file.write_all_at(&[final_image[target as usize] ^ 0x80], target)
            .unwrap();
        file.sync_all().unwrap();
        let damaged = fs::read(&source).unwrap();
        let reader = MemberReader::open(&source, id).unwrap();
        assert!(matches!(reader.recover_pool(0), Err(Error::Frame(_))));
        drop(reader);
        assert!(matches!(
            LocalPool::import(&source, id, 0),
            Err(Error::Frame(_))
        ));
        assert_eq!(fs::read(&source).unwrap(), damaged);
    }
}
