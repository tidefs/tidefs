// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io_error, raw_span, BlockStoreIdentity, RawPositionedIo, Result, StoreError};
use std::{fs::File, os::unix::fs::FileExt, path::Path};

pub(super) const CHECKPOINT_RECEIPT_SELECTION_CHANGED: &str =
    "raw checkpoint canonical receipt selectors changed";

const SLOTS: [u64; 2] = [raw_span::SLOTS_END, raw_span::SLOTS_END + raw_span::ALIGN];
pub(super) const DATA_START: u64 = SLOTS[1] + raw_span::ALIGN;
const LEN: usize = 80;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ReceiptBirth {
    pub sequence: u64,
    pub digest: [u8; 32],
}

impl ReceiptBirth {
    pub fn from_record(sequence: u64, parent: u64, roster_prepared: bool, payload: &[u8]) -> Self {
        let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:selected-receipt");
        hash.update(&sequence.to_le_bytes());
        hash.update(&parent.to_le_bytes());
        hash.update(&[u8::from(roster_prepared)]);
        hash.update(payload);
        Self { sequence, digest: *hash.finalize().as_bytes() }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Choice {
    generation: u64,
    receipt: Option<ReceiptBirth>,
}

impl Choice {
    const EMPTY: Self = Self { generation: 0, receipt: None };

    fn encode(self, id: BlockStoreIdentity) -> [u8; LEN] {
        let mut bytes = [0; LEN];
        bytes[..8].copy_from_slice(&self.generation.to_le_bytes());
        if let Some(birth) = self.receipt {
            bytes[8..16].copy_from_slice(&birth.sequence.to_le_bytes());
            bytes[16..48].copy_from_slice(&birth.digest);
        }
        let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:canonical-receipt-choice");
        hash.update(&id.pool_guid);
        hash.update(&id.device_guid);
        hash.update(&bytes[..48]);
        bytes[48..].copy_from_slice(hash.finalize().as_bytes());
        bytes
    }

    fn decode(bytes: [u8; LEN], id: BlockStoreIdentity) -> Option<Self> {
        let generation = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let sequence = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let choice = Self {
            generation,
            receipt: (sequence != 0).then(|| ReceiptBirth {
                sequence,
                digest: bytes[16..48].try_into().unwrap(),
            }),
        };
        (choice.encode(id) == bytes && (generation != 0 || choice.receipt.is_none()))
            .then_some(choice)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Selection {
    id: BlockStoreIdentity,
    choice: Choice,
    repair_slot: Option<usize>,
}

impl Selection {
    pub fn initialize(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<()> {
        let empty = Choice::EMPTY.encode(id);
        for offset in SLOTS {
            file.write_all_at(&empty, offset)
                .map_err(|source| io_error("initialize raw receipt selector", path, source))?;
        }
        Ok(())
    }

    pub fn recover(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<Self> {
        let mut read_error = None;
        let copies = SLOTS.map(|offset| {
            let mut bytes = [0; LEN];
            match file.read_exact_at(&mut bytes, offset) {
                Ok(()) => Choice::decode(bytes, id),
                Err(source) => {
                    read_error.get_or_insert(source);
                    None
                }
            }
        });
        let (choice, repair_slot) = match copies {
            [None, None] => return Err(match read_error {
                Some(source) => io_error("read raw receipt selector", path, source),
                None => invalid("no authenticated raw receipt selector"),
            }),
            [Some(a), None] => (a, Some(1)),
            [None, Some(b)] => (b, Some(0)),
            [Some(a), Some(b)] if a == b => (a, None),
            [Some(a), Some(b)] if a.generation.checked_add(1) == Some(b.generation) => (b, Some(0)),
            [Some(a), Some(b)] if b.generation.checked_add(1) == Some(a.generation) => (a, Some(1)),
            [Some(_), Some(_)] => return Err(invalid("raw receipt selector copies disagree")),
        };
        Ok(Self { id, choice, repair_slot })
    }

    /// An online checkpoint may not adopt or repair a choice it did not
    /// publish. A complete mismatch dominates an unread mate.
    pub(super) fn verify_checkpoint_predecessor(self, file: &File, path: &Path) -> Result<()> {
        self.verify_predecessor(file, path, None)
    }

    fn verify_predecessor(self, file: &File, path: &Path, skip_slot: Option<usize>) -> Result<()> {
        let expected = self.choice.encode(self.id);
        let mut read_error = None;
        for (slot, offset) in SLOTS.into_iter().enumerate() {
            if skip_slot == Some(slot) {
                continue;
            }
            let mut observed = [0; LEN];
            match RawPositionedIo::SingleAttempt.read_at(file, &mut observed, offset) {
                Ok(()) if observed != expected => {
                    return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
                }
                Ok(()) => {}
                Err(source) => {
                    read_error.get_or_insert(source);
                }
            }
        }
        if let Some(source) = read_error {
            return Err(io_error(
                "read raw receipt predecessor selector",
                path,
                source,
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn read_slot(file: &File, slot: usize) -> [u8; LEN] {
        let mut bytes = [0; LEN];
        file.read_exact_at(&mut bytes, SLOTS[slot]).unwrap();
        bytes
    }

    #[cfg(test)]
    pub(super) fn overwrite_slot(file: &File, slot: usize, bytes: &[u8; LEN]) {
        file.write_all_at(bytes, SLOTS[slot]).unwrap();
        file.sync_data().unwrap();
    }

    pub const fn is_virgin(self) -> bool {
        self.choice.generation == 0 && self.choice.receipt.is_none()
    }

    pub const fn is_initial_publication(self) -> bool {
        self.choice.generation == 1 && self.choice.receipt.is_some()
    }

    pub const fn receipt(self) -> Option<ReceiptBirth> {
        self.choice.receipt
    }

    pub(super) const fn needs_repair(self) -> bool {
        self.repair_slot.is_some()
    }

    pub fn repair(&mut self, file: &File, path: &Path) -> Result<()> {
        if let Some(slot) = self.repair_slot {
            // Cold recovery authorized repairing only this slot. A later
            // writer must still see the exact surviving choice before it
            // can reconstruct the mate or begin a new selection.
            self.verify_predecessor(file, path, Some(slot))?;
            self.write_copy(file, path, slot, self.choice)?;
            self.repair_slot = None;
        }
        Ok(())
    }

    pub fn activate(&mut self, file: &File, path: &Path, receipt: Option<ReceiptBirth>) -> Result<()> {
        if self.needs_repair() {
            self.repair(file, path)?;
        } else {
            // Normally both predecessor copies must match. Otherwise the
            // first selecting write could destroy its last surviving copy.
            self.verify_checkpoint_predecessor(file, path)?;
        }
        let generation = self.choice.generation.checked_add(1)
            .ok_or_else(|| invalid("raw receipt selector generation exhausted"))?;
        let next = Choice { generation, receipt };
        let first = (generation & 1) as usize;
        self.write_copy(file, path, first, next)?;
        self.write_copy(file, path, first ^ 1, next)?;
        // The second copy was just verified. Check the first again after
        // the second sync so a lost first copy cannot leave an acknowledged
        // checkpoint with only one witness. On error, leave recovery to import.
        self.verify_written_copy(file, path, first, &next.encode(self.id))?;
        self.choice = next;
        Ok(())
    }

    fn write_copy(&self, file: &File, path: &Path, slot: usize, choice: Choice) -> Result<()> {
        let bytes = choice.encode(self.id);
        file.write_all_at(&bytes, SLOTS[slot])
            .and_then(|()| file.sync_data())
            .map_err(|source| io_error("publish raw receipt selector", path, source))?;
        self.verify_written_copy(file, path, slot, &bytes)
    }

    fn verify_written_copy(
        &self,
        file: &File,
        path: &Path,
        slot: usize,
        expected: &[u8; LEN],
    ) -> Result<()> {
        let mut observed = [0; LEN];
        RawPositionedIo::SingleAttempt
            .read_at(file, &mut observed, SLOTS[slot])
            .map_err(|source| io_error("verify raw receipt selector after sync", path, source))?;
        if &observed != expected {
            return Err(invalid("raw receipt selector failed verification after sync"));
        }
        Ok(())
    }
}

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_pair_verification_rejects_loss_of_the_first_new_copy() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [0x56; 16], device_guid: [0x78; 16] };
        let receipt = ReceiptBirth { sequence: 24, digest: [0x24; 32] };
        Selection::initialize(file, path, id).unwrap();
        let selection = Selection::recover(file, path, id).unwrap();
        let next = Choice { generation: 1, receipt: Some(receipt) };
        let first = (next.generation & 1) as usize;
        selection.write_copy(file, path, first, next).unwrap();
        selection.write_copy(file, path, first ^ 1, next).unwrap();
        file.write_all_at(&[0; LEN], SLOTS[first]).unwrap();
        file.sync_data().unwrap();

        assert!(selection
            .verify_written_copy(file, path, first, &next.encode(id))
            .is_err());
        assert_eq!(Selection::recover(file, path, id).unwrap().receipt(), Some(receipt));
    }

    #[test]
    fn receipt_selection_handles_either_torn_copy_without_selecting_an_older_ack() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [0x12; 16], device_guid: [0x34; 16] };
        let old = ReceiptBirth { sequence: 12, digest: [0x12; 32] };
        let new = ReceiptBirth { sequence: 18, digest: [0x18; 32] };
        Selection::initialize(file, path, id).unwrap();
        let restore = || Selection::recover(file, path, id).unwrap();
        assert_eq!(restore().receipt(), None);
        assert!(Selection::recover(file, path, BlockStoreIdentity { device_guid: [0x35; 16], ..id }).is_err());
        restore().activate(file, path, Some(old)).unwrap();
        let erase = |slot: usize| file.write_all_at(&[0; LEN], SLOTS[slot]).unwrap();

        // The next generation writes slot 0 first; a failed write preserves 1.
        erase(0);
        assert_eq!(restore().receipt(), Some(old));
        restore().repair(file, path).unwrap();
        restore().write_copy(file, path, 0, Choice { generation: 2, receipt: Some(new) }).unwrap();
        assert_eq!(restore().receipt(), Some(new));
        erase(1);
        assert_eq!(restore().receipt(), Some(new));

        // Once both copies agree, losing either one cannot regress selection.
        restore().repair(file, path).unwrap();
        erase(0);
        assert_eq!(restore().receipt(), Some(new));
        restore().repair(file, path).unwrap();
        erase(1);
        assert_eq!(restore().receipt(), Some(new));
        restore().activate(file, path, None).unwrap();
        erase(0);
        assert_eq!(restore().receipt(), None);
        erase(1);
        assert!(Selection::recover(file, path, id).is_err());
    }
}
