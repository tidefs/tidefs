// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded cold oracle for a disposable variant. No mounted or worker caller.

use super::*;
use tidefs_canonical_frame::overwrite_arena::{
    compact::{Locator, VIEW_SLOT},
    ARENA_SLOTS,
};

const LAYOUT: &[u8; 8] = b"TIDQINT1";
const DESCRIPTOR: &[u8; 8] = b"TIDQIHD1";
const RECORD: &[u8; 8] = b"TIDQIRC1";
const BANK_START: u64 = 32;
const POSITIONS: usize = 2;
const BODY: usize = GRAIN_BYTES as usize;
const IMAGE: usize = FRAME_BYTES + BODY;
const BANK_PAGES: u64 = 2 * POSITIONS as u64 * (IMAGE / FRAME_BYTES) as u64;
const _: () = assert!(BANK_START > VIEW_SLOT && BANK_START + 2 + 2 * BANK_PAGES <= ARENA_SLOTS);
const TAG: usize = FRAME_BYTES - 32;

type Digest = [u8; 32];
type Bodies = [Vec<u8>; 3];

fn invalid() -> ImportError {
    refusal("invalid disposable inline intent window")
}

fn layout_key(key: &Digest) -> Digest {
    *blake3::keyed_hash(key, b"TIDEFS:disposable-inline-layout:v1\0").as_bytes()
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(field(bytes, at))
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    bytes[at..at + N].try_into().expect("fixed field")
}

fn put(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn page(slot: u64) -> u64 {
    Geometry::page_offset(slot).expect("fixed inline position")
}

fn base_frame(member: &Member, key: &Digest, base: Choice) -> Result<[u8; FRAME_BYTES]> {
    let mut frame = [0; FRAME_BYTES];
    base.encode(key, member.identity, &mut frame)
        .map_err(|_| invalid())?;
    Ok(frame)
}

fn is_base(base: Choice) -> bool {
    base.generation == 2 && base.root.slot == 0 && base.root.epoch == 1 && base.root.sequence == 8
}

struct Window {
    choice: Choice,
    secret: Digest,
}

impl Window {
    fn new(secret: &Digest, mut choice: Choice, descriptor: &[u8; FRAME_BYTES]) -> Self {
        choice.root.digest = *blake3::hash(descriptor).as_bytes();
        Self {
            choice,
            secret: *blake3::keyed_hash(secret, b"TIDEFS:disposable-inline-record:v1\0").as_bytes(),
        }
    }

    fn offset(&self, index: usize, copy: usize) -> u64 {
        let bank = self.choice.root.slot - BANK_START;
        page(BANK_START + 2 + bank * BANK_PAGES) + ((index * 2 + copy) * IMAGE) as u64
    }

    fn tag(&self, bytes: &[u8]) -> Digest {
        let mut h = blake3::Hasher::new_keyed(&self.secret);
        h.update(&bytes[..TAG]);
        h.update(&bytes[FRAME_BYTES..]);
        *h.finalize().as_bytes()
    }

    fn empty(&self, index: usize, image: &mut [u8]) {
        image.fill(0);
        image[..8].copy_from_slice(RECORD);
        image[8..40].copy_from_slice(&self.choice.root.digest);
        put(image, 40, index as u64 + 1);
        self.seal(image);
    }

    fn seal(&self, image: &mut [u8]) {
        let tag = self.tag(image);
        image[TAG..FRAME_BYTES].copy_from_slice(&tag);
    }

    fn check(&self, index: usize, image: &[u8]) -> Result<Copy> {
        if !exact_tag(&self.tag(image), &image[TAG..FRAME_BYTES]) {
            return Ok(Copy::Damaged);
        }
        if &image[..8] != RECORD
            || field::<32>(image, 8) != self.choice.root.digest
            || word(image, 40) != index as u64 + 1
            || image[136..TAG].iter().any(|&b| b != 0)
        {
            return Err(invalid());
        }
        match word(image, 48) {
            0 if image[56..TAG]
                .iter()
                .chain(&image[FRAME_BYTES..])
                .all(|&b| b == 0) =>
            {
                Ok(Copy::Empty)
            }
            1 if word(image, 56) < 3 => Ok(Copy::Record),
            _ => Err(invalid()),
        }
    }

    fn replay(
        &self,
        member: &File,
        state: &State,
        live: &mut Bodies,
        policy: ReadPolicy,
    ) -> Result<Prefix> {
        let mut images = [vec![0; IMAGE], vec![0; IMAGE]];
        let mut prefix = Prefix {
            versions: state.inodes.map(|inode| inode.version),
            last: self.choice.root.digest,
            count: 0,
        };
        for index in 0..POSITIONS {
            let mut observed = [Copy::Damaged; 2];
            for (copy, image) in images.iter_mut().enumerate() {
                member
                    .read_exact_at(image, self.offset(index, copy))
                    .map_err(compact_io)?;
                observed[copy] = self.check(index, image)?;
            }
            let record = match observed {
                [Copy::Empty, Copy::Empty] => continue,
                [Copy::Record, Copy::Record] if images[0] == images[1] => &images[0],
                [Copy::Record, Copy::Empty | Copy::Damaged] if policy == ReadPolicy::Cold => {
                    &images[0]
                }
                [Copy::Empty | Copy::Damaged, Copy::Record] if policy == ReadPolicy::Cold => {
                    &images[1]
                }
                _ => return Err(invalid()),
            };
            let mapping = word(record, 56) as usize;
            let inode = inode_for_mapping(mapping);
            let bytes = &mut live[mapping];
            if prefix.count != index
                || field::<32>(record, 64) != prefix.last
                || !exact_tag(&field(record, 96), blake3::hash(bytes).as_bytes())
                || word(record, 128) != prefix.versions[inode]
            {
                return Err(invalid());
            }
            prefix.versions[inode] = prefix.versions[inode].checked_add(1).ok_or_else(invalid)?;
            bytes.copy_from_slice(&record[FRAME_BYTES..]);
            prefix.last = field(record, TAG);
            prefix.count += 1;
        }
        Ok(prefix)
    }

    fn store(
        &self,
        file: &File,
        prefix: &Prefix,
        mapping: usize,
        old: &[u8],
        byte: u8,
    ) -> Result<()> {
        let index = prefix.count;
        let version = prefix.versions[inode_for_mapping(mapping)];
        version.checked_add(1).ok_or_else(invalid)?;
        let mut image = vec![0; IMAGE];
        self.empty(index, &mut image);
        put(&mut image, 48, 1);
        put(&mut image, 56, mapping as u64);
        image[64..96].copy_from_slice(&prefix.last);
        image[96..128].copy_from_slice(blake3::hash(old).as_bytes());
        put(&mut image, 128, version);
        image[FRAME_BYTES..].fill(byte);
        self.seal(&mut image);

        let offsets = [self.offset(index, 0), self.offset(index, 1)];
        // Unlike the volume label pair, these offsets are authorized by
        // the selected descriptor. The store/wait/readback rule is the same.
        for offset in offsets {
            file.write_all_at(&image, offset).map_err(compact_io)?;
        }
        file.sync_data().map_err(compact_io)?;
        let mut observed = vec![0; IMAGE];
        for offset in offsets {
            file.read_exact_at(&mut observed, offset)
                .map_err(compact_io)?;
            if observed != image {
                return Err(refusal("inline fixture receipt readback mismatch"));
            }
        }
        Ok(())
    }
}

fn inode_for_mapping(mapping: usize) -> usize {
    usize::from(mapping == 2)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReadPolicy {
    Cold,
    Append,
}

struct Prefix {
    versions: [u64; 2],
    last: Digest,
    count: usize,
}

struct Recovered {
    live: Bodies,
    retained: Bodies,
    armed: Option<(Window, Prefix)>,
    state: State,
    view: Retained,
    selected: Choice,
}

#[derive(Clone, Copy)]
enum Copy {
    Empty,
    Damaged,
    Record,
}

fn exact_tag(expected: &Digest, actual: &[u8]) -> bool {
    blake3::Hash::from_bytes(*expected) == blake3::Hash::from_bytes(actual.try_into().expect("tag"))
}

fn describe(
    member: &Member,
    key: &Digest,
    base: Choice,
    next: Choice,
) -> Result<[u8; FRAME_BYTES]> {
    let encoded = base_frame(member, key, base)?;
    let mut frame = [0; FRAME_BYTES];
    frame[..8].copy_from_slice(DESCRIPTOR);
    frame[8..24].copy_from_slice(&member.dataset.0);
    frame[24..120].copy_from_slice(&encoded[40..136]);
    frame[120..152].copy_from_slice(&encoded[TAG..]);
    put(&mut frame, 152, next.root.slot);
    put(&mut frame, 160, next.root.epoch);
    put(&mut frame, 168, next.generation);
    put(&mut frame, 176, 1); // First operation in epoch 2.
    frame[184..200].copy_from_slice(&member.identity.pool);
    frame[200..216].copy_from_slice(&member.identity.member);
    Ok(frame)
}

fn read_window(member: &Member, key: &Digest, choice: Choice) -> Result<(Choice, Option<Window>)> {
    if is_base(choice) {
        return Ok((choice, None));
    }
    if choice.generation != 3
        || choice.root.epoch != 2
        || choice.root.sequence != 0
        || !(BANK_START..BANK_START + 2).contains(&choice.root.slot)
    {
        return Err(invalid());
    }
    let mut frame = [0; FRAME_BYTES];
    member
        .file
        .read_exact_at(&mut frame, page(choice.root.slot))
        .map_err(compact_io)?;
    let prior = Choice {
        generation: word(&frame, 24),
        root: ArenaRef {
            slot: word(&frame, 32),
            epoch: word(&frame, 40),
            sequence: word(&frame, 48),
            digest: field(&frame, 56),
        },
        predecessor: field(&frame, 88),
    };
    let selector_key = member.format.selector_key(key);
    if !is_base(prior)
        || frame != describe(member, &selector_key, prior, choice)?
        || choice.predecessor != field(&base_frame(member, &selector_key, prior)?, TAG)
    {
        return Err(invalid());
    }
    let window = Window::new(key, choice, &frame);
    if window.choice != choice {
        return Err(invalid());
    }
    Ok((prior, Some(window)))
}

// Only the fixture can arm. Do not mount this layout or issue client work.
fn arm(member: &Member, key: &Digest) -> Result<Window> {
    let _drained = member.guard(FlockOperation::NonBlockingLockExclusive)?;
    let selector_key = member.format.selector_key(key);
    let ctx = |e| refusal(format!("inline fixture selector: {e:?}"));
    let mut publisher = Selector::new(&member.file, &selector_key, member.identity)
        .repair(|base| member.verify(base).map(|_| ()))
        .map_err(ctx)?;
    let old = publisher.head().map_err(ctx)?;
    if !is_base(old.choice()) {
        return Err(invalid());
    }
    let next = Choice {
        generation: 3,
        predecessor: old.tag(),
        root: ArenaRef {
            slot: BANK_START,
            epoch: 2,
            sequence: 0,
            digest: [0; 32],
        },
    };
    let descriptor = describe(member, &selector_key, old.choice(), next)?;
    let window = Window::new(key, next, &descriptor);
    member
        .file
        .write_all_at(&descriptor, page(next.root.slot))
        .map_err(compact_io)?;
    let mut empty = vec![0; IMAGE];
    for index in 0..POSITIONS {
        window.empty(index, &mut empty);
        for copy in 0..2 {
            member
                .file
                .write_all_at(&empty, window.offset(index, copy))
                .map_err(compact_io)?;
        }
    }
    publisher
        .publish(window.choice, |choice| {
            let (base, selected) =
                read_window(member, key, choice).map_err(|_| SelectorError::UnverifiedClosure)?;
            let selected = selected.ok_or(SelectorError::UnverifiedClosure)?;
            member.verify(base)?;
            for index in 0..POSITIONS {
                for copy in 0..2 {
                    member
                        .file
                        .read_exact_at(&mut empty, selected.offset(index, copy))?;
                    if !matches!(selected.check(index, &empty), Ok(Copy::Empty)) {
                        return Err(SelectorError::UnverifiedClosure);
                    }
                }
            }
            Ok(())
        })
        .map_err(ctx)?;
    Ok(window)
}

pub fn create(
    path: &Path,
    locks: &Path,
    id: Identity,
    dataset: DatasetId,
    key: &Digest,
) -> Result<()> {
    let key = layout_key(key);
    fixture::create_layout(path, id, dataset, &key, (8, false, false), LAYOUT)?;
    let member = open_layout(path, locks, id, true, LAYOUT)?;
    let result = arm(&member, &key);
    member.finish()?;
    result.map(|_| ())
}

fn load(member: &Member, key: &Digest, policy: ReadPolicy) -> Result<Recovered> {
    let selector_key = member.format.selector_key(key);
    let ctx = |e| refusal(format!("inline cold selector: {e:?}"));
    let mut result = None;
    Selector::new(&member.file, &selector_key, member.identity)
        .recover(|choice| {
            result = Some(read_bodies(member, key, choice, policy));
            if result.as_ref().is_some_and(|r| r.is_ok()) {
                Ok(())
            } else {
                Err(SelectorError::UnverifiedClosure)
            }
        })
        .map_err(ctx)?;
    result.expect("verified selected closure")
}

fn read_bodies(
    member: &Member,
    key: &Digest,
    choice: Choice,
    policy: ReadPolicy,
) -> Result<Recovered> {
    let (base, window) = if choice.root.slot == fold::DESCRIPTOR_SLOT {
        (fold::read_descriptor(member, choice)?, None)
    } else {
        read_window(member, key, choice)?
    };
    let (state, view) =
        Member::verify_metadata(&member.file, member.format, base).map_err(|_| invalid())?;
    let bodies = |mappings: [Locator; 3]| -> Result<Bodies> {
        let mut bodies = std::array::from_fn(|_| vec![0; BODY]);
        for (loc, dst) in mappings.into_iter().zip(&mut bodies) {
            let offset = member.geometry.data_offset(loc.grain).ok_or_else(invalid)?;
            member.file.read_exact_at(dst, offset).map_err(compact_io)?;
            if !exact_tag(&loc.digest, blake3::hash(dst).as_bytes()) {
                return Err(invalid());
            }
        }
        Ok(bodies)
    };
    let mut live = bodies(state.mappings)?;
    let retained = bodies(view.mappings)?;
    let armed = if let Some(window) = window {
        let prefix = window.replay(&member.file, &state, &mut live, policy)?;
        Some((window, prefix))
    } else {
        None
    };
    Ok(Recovered {
        live,
        retained,
        armed,
        state,
        view,
        selected: choice,
    })
}

/// Stream exactly three live grains followed by the three retained grains,
/// after the whole read-only interpretation and claim release succeed.
pub fn recover(
    path: &Path,
    locks: &Path,
    id: Identity,
    dataset: DatasetId,
    key: &Digest,
    mut out: impl io::Write,
) -> Result<usize> {
    let Recovered {
        live,
        retained,
        armed,
        ..
    } = with_layout(path, locks, id, dataset, false, |member| {
        load(member, &layout_key(key), ReadPolicy::Cold)
    })?;
    let count = armed.map_or(0, |(_, prefix)| prefix.count);
    for body in live.iter().chain(&retained) {
        out.write_all(body).map_err(compact_io)?;
    }
    Ok(count)
}

fn with_layout<T>(
    path: &Path,
    locks: &Path,
    id: Identity,
    dataset: DatasetId,
    writable: bool,
    action: impl FnOnce(&Member) -> Result<T>,
) -> Result<T> {
    let member = open_layout(path, locks, id, writable, LAYOUT)?;
    let result = (|| {
        let _drained = member.guard(FlockOperation::NonBlockingLockExclusive)?;
        if member.dataset != dataset {
            return Err(invalid());
        }
        action(&member)
    })();
    member.finish()?;
    result
}

/// Offline fixture only. The caller must explicitly name the next position;
/// no partial predecessor or populated target can be reused by an append.
pub fn submit(
    path: &Path,
    locks: &Path,
    id: Identity,
    dataset: DatasetId,
    key: &Digest,
    (position, mapping, byte): (usize, usize, u8),
) -> Result<()> {
    if !(1..=POSITIONS).contains(&position) || mapping >= 3 {
        return Err(invalid());
    }
    with_layout(path, locks, id, dataset, true, |member| {
        let Recovered { live, armed, .. } = load(member, &layout_key(key), ReadPolicy::Append)?;
        let (window, prefix) = armed.ok_or_else(invalid)?;
        if prefix.count + 1 != position {
            return Err(invalid());
        }
        window.store(&member.file, &prefix, mapping, &live[mapping], byte)
    })
}

mod fold;
pub use fold::fold;

#[cfg(test)]
mod tests;
