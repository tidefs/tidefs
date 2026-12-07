// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded redo for a batch of local block writes sharing one canonical root.
use super::*;
use std::os::unix::fs::FileExt;

pub(super) const LIMIT: usize = 24;
pub(super) const WRITE_BYTES: usize = 4096;
const MAGIC: &[u8; 8] = b"TIDEVINT";
const START: u64 = crate::root::REDO_LABEL_END;
const SLOT: usize = 2 * WRITE_BYTES;
const PAYLOAD: usize = 128;
const CHECKSUM: usize = PAYLOAD + WRITE_BYTES;
const _: () = assert!(START + 2 * LIMIT as u64 * SLOT as u64 <= LABEL_AREA_BYTES);

type Image = [u8; SLOT];

pub(super) struct Write {
    pub offset: u64,
    pub bytes: [u8; WRITE_BYTES],
}

pub(super) struct Batch {
    pub base: RootStamp,
    pub dataset: DatasetId,
    pub writes: Vec<Write>,
}

fn position(g: u64, n: usize) -> u64 {
    debug_assert!(n < LIMIT);
    include!("intent_offset.inc")
}

fn word(bytes: &Image, at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

impl Batch {
    pub fn new(base: RootStamp, dataset: DatasetId) -> Self {
        Self {
            base,
            dataset,
            writes: Vec::new(),
        }
    }

    pub(super) fn updates(&self) -> impl Iterator<Item = (u64, VolumeUpdate<'_>)> {
        self.writes
            .iter()
            .map(|w| (w.offset, VolumeUpdate::Write(&w.bytes)))
    }

    fn encode(&self, r: &MemberReader, n: usize, w: &Write) -> Image {
        let mut bytes = [0; SLOT];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..24].copy_from_slice(&r.identity.pool);
        bytes[24..40].copy_from_slice(&r.identity.member);
        bytes[40..48].copy_from_slice(&self.base.generation.get().to_le_bytes());
        bytes[48..80].copy_from_slice(&self.base.digest);
        bytes[80..96].copy_from_slice(&self.dataset.0);
        bytes[96..104].copy_from_slice(&(n as u64).to_le_bytes());
        bytes[104..112].copy_from_slice(&w.offset.to_le_bytes());
        bytes[PAYLOAD..CHECKSUM].copy_from_slice(&w.bytes);
        let digest = blake3::hash(&bytes[..CHECKSUM]);
        bytes[CHECKSUM..CHECKSUM + 32].copy_from_slice(digest.as_bytes());
        bytes
    }

    fn confirm_pair(&self, r: &MemberReader, n: usize, bytes: &Image) -> Result<(), Error> {
        let at = position(self.base.generation.get(), n);
        for offset in [r.layout.backup() + at, at] {
            let mut observed = [0; SLOT];
            r.file.read_exact_at(&mut observed, offset)?;
            if &observed != bytes {
                return Err(Error::ReadbackMismatch);
            }
        }
        Ok(())
    }

    pub fn confirm_held(&self, r: &MemberReader) -> Result<(), Error> {
        for (n, write) in self.writes.iter().enumerate() {
            self.confirm_pair(r, n, &self.encode(r, n, write))?;
        }
        Ok(())
    }

    pub fn append(&mut self, r: &MemberReader, w: Write) -> Result<(), Error> {
        let n = self.writes.len();
        if n >= LIMIT || w.offset % WRITE_BYTES as u64 != 0 {
            return Err(Error::InvalidVolumeIntent);
        }
        let bytes = self.encode(r, n, &w);
        let at = position(self.base.generation.get(), n);
        let offsets = [r.layout.backup() + at, at];
        for offset in offsets {
            r.file.write_all_at(&bytes, offset)?;
        }
        // Both independently readable copies are complete before acknowledgment.
        #[cfg(target_os = "linux")]
        r.file.sync_data()?;
        #[cfg(not(target_os = "linux"))]
        r.file.sync_all()?;
        self.confirm_pair(r, n, &bytes)?;
        self.writes.push(w);
        Ok(())
    }

    pub fn read(r: &MemberReader, base: RootStamp) -> Result<Option<Self>, Error> {
        if r.layout.format != crate::MemberFormat::Replayable {
            return Ok(None);
        }
        let mut batch: Option<Self> = None;
        // A higher base cannot have written an intent before its authoritative
        // checkpoint was stable. Observe both windows to refuse such a fallback.
        for bank in 0..2 {
            let mut gap = false;
            for n in 0..LIMIT {
                let at = position(bank, n);
                let mut selected = None;
                for offset in [at, r.layout.backup() + at] {
                    let mut image = [0; SLOT];
                    r.file.read_exact_at(&mut image, offset)?;
                    if &image[..8] != MAGIC
                        || blake3::hash(&image[..CHECKSUM]).as_bytes()
                            != &image[CHECKSUM..CHECKSUM + 32]
                    {
                        continue;
                    }
                    let g = word(&image, 40);
                    if g == 0
                        || g % 2 != bank
                        || word(&image, 96) != n as u64
                        || image[8..24] != r.identity.pool
                        || image[24..40] != r.identity.member
                        || image[112..PAYLOAD]
                            .iter()
                            .chain(&image[CHECKSUM + 32..])
                            .any(|&b| b != 0)
                        || word(&image, 104) > i64::MAX as u64 - WRITE_BYTES as u64
                        || word(&image, 104) % WRITE_BYTES as u64 != 0
                        || g > base.generation.get()
                    {
                        return Err(Error::InvalidVolumeIntent);
                    }
                    if g < base.generation.get() {
                        continue;
                    }
                    if image[48..80] != base.digest
                        || selected.as_ref().is_some_and(|x| *x != image)
                    {
                        return Err(Error::InvalidVolumeIntent);
                    }
                    selected = Some(image);
                }
                let Some(image) = selected else {
                    gap = true;
                    continue;
                };
                if !include!("intent_accept_slot.inc") {
                    return Err(Error::InvalidVolumeIntent);
                }
                let dataset = DatasetId(image[80..96].try_into().unwrap());
                let batch = batch.get_or_insert_with(|| Self::new(base, dataset));
                if batch.dataset != dataset {
                    return Err(Error::InvalidVolumeIntent);
                }
                batch.writes.push(Write {
                    offset: word(&image, 104),
                    bytes: image[PAYLOAD..CHECKSUM].try_into().unwrap(),
                });
            }
        }
        Ok(batch)
    }

    pub fn check_range(&self, capacity: u64) -> Result<(), Error> {
        for w in &self.writes {
            range(capacity, w.offset, WRITE_BYTES)?;
        }
        Ok(())
    }

    pub fn overlay(&self, offset: u64, bytes: &mut [u8]) {
        let end = offset + bytes.len() as u64;
        for w in &self.writes {
            let begin = offset.max(w.offset);
            let limit = end.min(w.offset + WRITE_BYTES as u64);
            if begin < limit {
                bytes[(begin - offset) as usize..(limit - offset) as usize].copy_from_slice(
                    &w.bytes[(begin - w.offset) as usize..(limit - w.offset) as usize],
                );
            }
        }
    }
}
