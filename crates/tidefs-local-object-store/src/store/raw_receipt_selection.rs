// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io_error, raw_span, BlockStoreIdentity, RawPositionedIo, Result, StoreError};
use std::{fs::File, os::unix::fs::FileExt, path::Path};

pub(super) const CHECKPOINT_RECEIPT_SELECTION_CHANGED: &str =
    "raw checkpoint canonical receipt selectors changed";

const SLOTS: [u64; 2] = [raw_span::SLOTS_END, raw_span::SLOTS_END + raw_span::ALIGN];
const WITNESS: usize = 2;
const WITNESS_OFFSET: u64 = SLOTS[1] + raw_span::ALIGN;
const OFFSETS: [u64; 3] = [SLOTS[0], SLOTS[1], WITNESS_OFFSET];
pub(super) const DATA_START: u64 = WITNESS_OFFSET + raw_span::ALIGN;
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Selection {
    id: BlockStoreIdentity,
    choice: Choice,
    repair_mask: u8,
}

/// A candidate has no authority until it was verified across the prepare
/// barrier, and both of its ordinary selector copies are durably installed.
#[derive(Debug)]
pub(super) struct PreparedActivation {
    predecessor: Selection,
    next: Choice,
}

/// Constructed only after verifying all three durable copies of the choice.
struct VerifiedActivation {
    predecessor: Selection,
    next: Choice,
}

impl PreparedActivation {
    pub(super) fn write_witness(
        predecessor: Selection, file: &File, path: &Path, receipt: Option<ReceiptBirth>,
    ) -> Result<Self> {
        predecessor.verify_checkpoint_predecessor(file, path)?;
        let generation = predecessor.choice.generation.checked_add(1)
            .ok_or_else(|| invalid("raw receipt selector generation exhausted"))?;
        let next = Choice { generation, receipt };
        Selection::write_choice(file, path, WITNESS, &next.encode(predecessor.id))?;
        Ok(Self { predecessor, next })
    }

    pub(super) fn verify_witness(&self, file: &File, path: &Path) -> Result<()> {
        Selection::verify_written_copy(file, path, WITNESS, &self.next.encode(self.predecessor.id))
    }

    pub(super) fn binds(&self, predecessor: Selection, receipt: Option<ReceiptBirth>) -> bool {
        self.predecessor == predecessor && self.next.receipt == receipt
    }

    fn execute(self, file: &File, path: &Path, prepared_barrier: bool) -> Result<VerifiedActivation> {
        let predecessor = self.predecessor;
        let bytes = self.next.encode(predecessor.id);
        let first = (self.next.generation & 1) as usize;
        if prepared_barrier {
            // Until this point the witness was not allowed to publish on
            // its own. It now covers a joint tear of the two live writes.
            // Confirm all three observations still belong to this transition.
            predecessor.verify_predecessor(file, path, 1 << WITNESS)?;
            self.verify_witness(file, path)?;
            Selection::write_choice(file, path, first, &bytes)?;
            Selection::write_choice(file, path, first ^ 1, &bytes)?;
            Selection::sync_choices(file, path)?;
        } else {
            // A general caller already sealed the receipt, but this witness
            // has not crossed a barrier. Keep the two ordered writes here.
            Selection::write_copy(file, path, first, &bytes)?;
            self.verify_witness(file, path)?;
            Selection::write_choice(file, path, first ^ 1, &bytes)?;
            Selection::sync_choices(file, path)?;
        }
        for slot in 0..OFFSETS.len() {
            Selection::verify_written_copy(file, path, slot, &bytes)?;
        }
        Ok(VerifiedActivation { predecessor, next: self.next })
    }
}

impl Selection {
    pub fn initialize(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<()> {
        let empty = Choice::EMPTY.encode(id);
        for offset in OFFSETS {
            file.write_all_at(&empty, offset)
                .map_err(|source| io_error("initialize raw receipt selector", path, source))?;
        }
        Ok(())
    }

    pub fn recover(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<Self> {
        let mut read_error = None;
        let copies = OFFSETS.map(|offset| {
            let mut bytes = [0; LEN];
            match file.read_exact_at(&mut bytes, offset) {
                Ok(()) => Choice::decode(bytes, id),
                Err(source) => {
                    read_error.get_or_insert(source);
                    None
                }
            }
        });
        let [a, b, witness] = copies;
        let choice = match (a, b) {
            (None, None) => witness.ok_or_else(|| match read_error {
                Some(source) => io_error("read raw receipt selector", path, source),
                None => invalid("no authenticated raw receipt selector"),
            })?,
            (Some(choice), None) | (None, Some(choice)) => choice,
            (Some(a), Some(b)) if a == b => a,
            (Some(a), Some(b)) if a.generation.checked_add(1) == Some(b.generation) => b,
            (Some(a), Some(b)) if b.generation.checked_add(1) == Some(a.generation) => a,
            (Some(_), Some(_)) => return Err(invalid("raw receipt selector copies disagree")),
        };
        if witness.is_some_and(|w| w.generation.abs_diff(choice.generation) > 1
            || (w.generation == choice.generation && w != choice))
        {
            return Err(invalid("raw receipt witness disagrees with the selected birth"));
        }
        let repair_mask = copies.iter().enumerate().fold(0, |mask, (slot, copy)| {
            if *copy == Some(choice) { mask } else { mask | (1 << slot) }
        });
        Ok(Self { id, choice, repair_mask })
    }

    /// An online checkpoint may not adopt or repair a choice it did not
    /// publish. A complete mismatch dominates an unread mate.
    pub(super) fn verify_checkpoint_predecessor(self, file: &File, path: &Path) -> Result<()> {
        self.verify_predecessor(file, path, 0)
    }

    fn verify_predecessor(self, file: &File, path: &Path, skip_mask: u8) -> Result<()> {
        let expected = self.choice.encode(self.id);
        let mut read_error = None;
        for (slot, offset) in OFFSETS.into_iter().enumerate() {
            if skip_mask & (1 << slot) != 0 {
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
        file.read_exact_at(&mut bytes, OFFSETS[slot]).unwrap();
        bytes
    }

    #[cfg(test)]
    pub(super) fn overwrite_slot(file: &File, slot: usize, bytes: &[u8; LEN]) {
        file.write_all_at(bytes, OFFSETS[slot]).unwrap();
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
        self.repair_mask != 0
    }

    pub fn repair(&mut self, file: &File, path: &Path) -> Result<()> {
        if !self.needs_repair() {
            return Ok(());
        }
        // Never overwrite the exact choice that authorized recovery. If
        // only one normal copy survived, keep it through the repair barrier.
        self.verify_predecessor(file, path, self.repair_mask)?;
        let bytes = self.choice.encode(self.id);
        for slot in 0..OFFSETS.len() {
            if self.repair_mask & (1 << slot) != 0 {
                Self::write_choice(file, path, slot, &bytes)?;
            }
        }
        Self::sync_choices(file, path)?;
        for slot in 0..OFFSETS.len() {
            Self::verify_written_copy(file, path, slot, &bytes)?;
        }
        self.repair_mask = 0;
        Ok(())
    }

    pub fn activate(&mut self, file: &File, path: &Path, receipt: Option<ReceiptBirth>) -> Result<()> {
        self.repair(file, path)?;
        let activation = PreparedActivation::write_witness(*self, file, path, receipt)?;
        self.accept(activation.execute(file, path, false)?)
    }

    pub(super) fn activate_prepared(
        &mut self, file: &File, path: &Path, receipt: Option<ReceiptBirth>, activation: PreparedActivation,
    ) -> Result<()> {
        if !activation.binds(*self, receipt) {
            return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
        }
        self.accept(activation.execute(file, path, true)?)
    }

    fn accept(&mut self, verified: VerifiedActivation) -> Result<()> {
        if *self != verified.predecessor {
            return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
        }
        self.choice = verified.next;
        Ok(())
    }

    fn write_choice(file: &File, path: &Path, slot: usize, bytes: &[u8; LEN]) -> Result<()> {
        file.write_all_at(bytes, OFFSETS[slot])
            .map_err(|source| io_error("publish raw receipt selector", path, source))
    }

    fn sync_choices(file: &File, path: &Path) -> Result<()> {
        file.sync_data().map_err(|source| io_error("publish raw receipt selector", path, source))
    }

    fn write_copy(file: &File, path: &Path, slot: usize, bytes: &[u8; LEN]) -> Result<()> {
        Self::write_choice(file, path, slot, bytes)?;
        Self::sync_choices(file, path)?;
        Self::verify_written_copy(file, path, slot, bytes)
    }

    fn verify_written_copy(
        file: &File,
        path: &Path,
        slot: usize,
        expected: &[u8; LEN],
    ) -> Result<()> {
        let mut observed = [0; LEN];
        RawPositionedIo::SingleAttempt
            .read_at(file, &mut observed, OFFSETS[slot])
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
    fn verified_activation_cannot_change_a_different_live_choice() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [1; 16], device_guid: [2; 16] };
        let receipt = Some(ReceiptBirth { sequence: 24, digest: [3; 32] });
        Selection::initialize(file, path, id).unwrap();
        let mut current = Selection::recover(file, path, id).unwrap();
        let predecessor = current;
        let verified = PreparedActivation::write_witness(predecessor, file, path, receipt).unwrap().execute(file, path, false).unwrap();
        assert_eq!(current, predecessor);
        assert_eq!(Selection::recover(file, path, id).unwrap().receipt(), receipt);

        let mut different_member = Selection { id: BlockStoreIdentity { device_guid: [4; 16], ..id }, ..predecessor };
        let mut different_choice = Selection { choice: Choice { generation: 1, receipt: None }, ..predecessor };
        for other in [&mut different_member, &mut different_choice] {
            let original = *other;
            assert!(other.accept(VerifiedActivation { predecessor, next: verified.next }).is_err());
            assert_eq!(*other, original);
        }
        current.accept(verified).unwrap();
        assert_eq!(current, Selection::recover(file, path, id).unwrap());
        let selected = [Selection::read_slot(file, 0), Selection::read_slot(file, 1)];
        assert!(PreparedActivation::write_witness(predecessor, file, path, None).is_err());
        assert_eq!([Selection::read_slot(file, 0), Selection::read_slot(file, 1)], selected);
    }

    #[test]
    fn bounded_witness_preserves_the_predecessor_until_activation_and_survives_joint_tear() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [0x12; 16], device_guid: [0x34; 16] };
        let old = ReceiptBirth { sequence: 12, digest: [0x12; 32] };
        let new = ReceiptBirth { sequence: 18, digest: [0x18; 32] };
        Selection::initialize(file, path, id).unwrap();
        let reopen = || Selection::recover(file, path, id).unwrap();
        let mut current = reopen();
        current.activate(file, path, Some(old)).unwrap();
        let activation = PreparedActivation::write_witness(current, file, path, Some(new)).unwrap();
        Selection::sync_choices(file, path).unwrap();
        activation.verify_witness(file, path).unwrap();
        assert_eq!(reopen().receipt(), Some(old));
        let old_bytes = Selection::read_slot(file, 0);
        Selection::overwrite_slot(file, 0, &[0; LEN]);
        assert_eq!(reopen().receipt(), Some(old));
        Selection::overwrite_slot(file, 0, &old_bytes);
        assert!(current.activate_prepared(file, path, Some(old), activation).is_err());
        assert_eq!(reopen().receipt(), Some(old));
        reopen().repair(file, path).unwrap();

        let activation = PreparedActivation::write_witness(current, file, path, Some(new)).unwrap();
        Selection::sync_choices(file, path).unwrap();
        current.activate_prepared(file, path, Some(new), activation).unwrap();
        for slot in 0..SLOTS.len() {
            Selection::overwrite_slot(file, slot, &[0; LEN]);
        }
        let mut recovered = reopen();
        assert_eq!(recovered.receipt(), Some(new));
        assert!(recovered.needs_repair());
        recovered.repair(file, path).unwrap();
        assert_eq!(recovered, current);
        assert_eq!(reopen(), current);
        for slot in 0..OFFSETS.len() {
            Selection::overwrite_slot(file, slot, &[0; LEN]);
        }
        assert!(Selection::recover(file, path, id).is_err());
    }

    #[test]
    fn final_pair_verification_rejects_loss_of_the_first_new_copy() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [0x56; 16], device_guid: [0x78; 16] };
        let receipt = ReceiptBirth { sequence: 24, digest: [0x24; 32] };
        Selection::initialize(file, path, id).unwrap();
        let next = Choice { generation: 1, receipt: Some(receipt) };
        let first = (next.generation & 1) as usize;
        Selection::write_copy(file, path, first, &next.encode(id)).unwrap();
        Selection::write_copy(file, path, first ^ 1, &next.encode(id)).unwrap();
        file.write_all_at(&[0; LEN], SLOTS[first]).unwrap();
        file.sync_data().unwrap();

        assert!(Selection::verify_written_copy(file, path, first, &next.encode(id))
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
        Selection::write_copy(file, path, 0, &Choice { generation: 2, receipt: Some(new) }.encode(id)).unwrap();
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
        assert_eq!(restore().receipt(), None);
        Selection::overwrite_slot(file, WITNESS, &[0; LEN]);
        assert!(Selection::recover(file, path, id).is_err());
    }
}
