// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The canonical mirrored volume intent window, independent of I/O and allocation.
use super::{
    member_label::{MemberIdentity, LABEL_AREA_BYTES},
    redo_layout,
    wire::{DatasetId, FRAME_BYTES},
};
use core::num::NonZeroU64;

pub const LIMIT: usize = 24;
pub const WRITE_BYTES: usize = FRAME_BYTES;
const MAGIC: &[u8; 8] = b"TIDEVINT";
const START: u64 = redo_layout::LABEL_END;
const SLOT: usize = 2 * WRITE_BYTES;
const PAYLOAD: usize = 128;
const CHECKSUM: usize = PAYLOAD + WRITE_BYTES;
const _: () = assert!(START + 2 * LIMIT as u64 * SLOT as u64 <= LABEL_AREA_BYTES);

/// Relative byte bounds of both complete intent banks in one label area.
/// A fresh regular-file member may materialize these logically blank bytes
/// without moving or authenticating any on-disk records.
#[allow(dead_code)] // Not needed by adapters that never create members.
pub const BLANK_BANKS: core::ops::Range<u64> = START..START + 2 * LIMIT as u64 * SLOT as u64;

pub type Image = [u8; SLOT];

#[derive(Clone, Copy)]
pub struct Base {
    pub identity: MemberIdentity,
    pub generation: NonZeroU64,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy)]
pub struct Write<'a> {
    pub dataset: DatasetId,
    pub offset: u64,
    pub bytes: &'a [u8; WRITE_BYTES],
}

#[derive(Debug, Eq, PartialEq)]
pub enum ScanError<E> {
    Io(E),
    Invalid,
}

pub fn position(g: u64, n: usize) -> u64 {
    assert!(n < LIMIT);
    include!("intent_offset.inc")
}

fn word(bytes: &Image, at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

pub fn encode_into(
    base: Base,
    n: usize,
    write: Write<'_>,
    image: &mut Image,
    hash: impl FnOnce(&[u8]) -> [u8; 32],
) {
    assert!(n < LIMIT);
    image.fill(0);
    image[..8].copy_from_slice(MAGIC);
    image[8..24].copy_from_slice(&base.identity.pool);
    image[24..40].copy_from_slice(&base.identity.member);
    image[40..48].copy_from_slice(&base.generation.get().to_le_bytes());
    image[48..80].copy_from_slice(&base.digest);
    image[80..96].copy_from_slice(&write.dataset.0);
    image[96..104].copy_from_slice(&(n as u64).to_le_bytes());
    image[104..112].copy_from_slice(&write.offset.to_le_bytes());
    image[PAYLOAD..CHECKSUM].copy_from_slice(write.bytes);
    let digest = hash(&image[..CHECKSUM]);
    image[CHECKSUM..CHECKSUM + 32].copy_from_slice(&digest);
}

/// I/O against the same exclusively held member used to validate the base
/// and reserve capacity to checkpoint the projected prefix. A failed store
/// or barrier is uncertain: the caller must fence rather than reuse a slot.
pub trait ReceiptIo {
    type Error;

    fn store(&mut self, offset: u64, image: &Image) -> Result<(), Self::Error>;
    fn stabilize(&mut self) -> Result<(), Self::Error>;
    fn read(&mut self, offset: u64, image: &mut Image) -> Result<(), Self::Error>;
}

#[derive(Debug, Eq, PartialEq)]
pub enum ReceiptError<E> {
    Io(E),
    Readback,
}

/// Bind an intent to one in-window position on each mirror. `backup` is the
/// start of the already validated backup label area of the held member.
pub struct Pair([u64; 2]);

impl Pair {
    pub fn new(base: Base, index: usize, backup: u64) -> Option<Self> {
        if index >= LIMIT {
            return None;
        }
        let at = position(base.generation.get(), index);
        let mirror = backup.checked_add(at)?;
        (backup >= LABEL_AREA_BYTES && mirror.checked_add(SLOT as u64).is_some())
            .then_some(Self([mirror, at]))
    }

    /// Confirm only after both full stores and a stability barrier. Neither
    /// this function nor the backing port may publish an in-memory receipt
    /// until both complete images have been read back exactly.
    pub fn publish<P: ReceiptIo>(
        &self,
        port: &mut P,
        image: &Image,
        observed: &mut Image,
    ) -> Result<(), ReceiptError<P::Error>> {
        for offset in self.0 {
            port.store(offset, image).map_err(ReceiptError::Io)?;
        }
        port.stabilize().map_err(ReceiptError::Io)?;
        self.confirm(port, image, observed)
    }

    /// Recheck a previously acknowledged pair before folding the live
    /// prefix into a checkpoint. Do not repair a mismatch from RAM.
    pub fn confirm<P: ReceiptIo>(
        &self,
        port: &mut P,
        image: &Image,
        observed: &mut Image,
    ) -> Result<(), ReceiptError<P::Error>> {
        for offset in self.0 {
            port.read(offset, observed).map_err(ReceiptError::Io)?;
            if observed != image {
                return Err(ReceiptError::Readback);
            }
        }
        Ok(())
    }
}

fn current(
    base: Base,
    bank: u64,
    n: usize,
    image: &Image,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<bool, ()> {
    // A torn or unused copy is not authority. An intact but misplaced or
    // misbound copy is negative evidence; do not silently select around it.
    if &image[..8] != MAGIC || hash(&image[..CHECKSUM]) != image[CHECKSUM..CHECKSUM + 32] {
        return Ok(false);
    }
    let g = word(image, 40);
    let at = word(image, 104);
    if g == 0
        || g % 2 != bank
        || word(image, 96) != n as u64
        || image[8..24] != base.identity.pool
        || image[24..40] != base.identity.member
        || image[112..PAYLOAD]
            .iter()
            .chain(&image[CHECKSUM + 32..])
            .any(|&b| b != 0)
        || at > i64::MAX as u64 - WRITE_BYTES as u64
        || at % WRITE_BYTES as u64 != 0
        || g > base.generation.get()
    {
        return Err(());
    }
    if g < base.generation.get() {
        return Ok(false);
    }
    if image[48..80] != base.digest {
        return Err(());
    }
    Ok(true)
}

/// Check both complete banks. One authentic matching copy suffices after a
/// cut; mismatched copies and a gap in the current prefix fail closed. The
/// observer stages an ordered prefix; it may only use the output on success.
/// A localized read error may be staged for repair only with an exact current
/// mate. The observer receives the unreadable offset and the mate's image;
/// it must not repair or replay before the complete scan succeeds.
/// The caller owns custody, supplies bounded scratch, and checks the chosen
/// dataset and ranges against the authenticated current catalog before replay.
pub fn scan<E>(
    base: Base,
    backup: u64,
    [a, b]: &mut [Image; 2],
    mut read: impl FnMut(u64, &mut Image) -> Result<(), E>,
    media_error: impl Fn(&E) -> bool,
    hash: impl Fn(&[u8]) -> [u8; 32],
    mut observe: impl FnMut(Write<'_>, Option<(u64, &Image)>),
) -> Result<Option<DatasetId>, ScanError<E>> {
    let mut dataset = None;
    for bank in 0..2 {
        let mut gap = false;
        for n in 0..LIMIT {
            let at = position(bank, n);
            let mut selected = None;
            let mut failed = None;
            for (off, image) in [(at, &mut *a), (backup + at, &mut *b)] {
                match read(off, image) {
                    Ok(()) => (),
                    Err(error) if media_error(&error) && failed.is_none() => {
                        failed = Some((off, error));
                        continue;
                    }
                    Err(error) => return Err(ScanError::Io(error)),
                }
                if current(base, bank, n, image, &hash).map_err(|()| ScanError::Invalid)? {
                    if selected.is_some_and(|earlier: &Image| earlier != image) {
                        return Err(ScanError::Invalid);
                    }
                    selected = Some(&*image);
                }
            }
            let Some(image) = selected else {
                if let Some((_, error)) = failed {
                    return Err(ScanError::Io(error));
                }
                gap = true;
                continue;
            };
            let accepted = include!("intent_accept_slot.inc");
            if !accepted {
                return Err(ScanError::Invalid);
            }
            let id = DatasetId(image[80..96].try_into().unwrap());
            if dataset.is_some_and(|prior| prior != id) {
                return Err(ScanError::Invalid);
            }
            dataset = Some(id);
            observe(
                Write {
                    dataset: id,
                    offset: word(image, 104),
                    bytes: image[PAYLOAD..CHECKSUM].try_into().unwrap(),
                },
                failed.map(|(offset, _)| (offset, image)),
            );
        }
    }
    Ok(dataset)
}
