// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io_error, BlockStoreIdentity, RawPositionedIo, Result, StoreError};
use super::raw_receipt_wire::{select, Choice, ChoiceError, LEN, OFFSETS, WITNESS};
pub(super) use super::raw_receipt_wire::ReceiptBirth;
use std::{fs::File, os::unix::fs::FileExt, path::Path};

pub(super) const CHECKPOINT_RECEIPT_SELECTION_CHANGED: &str =
    "raw checkpoint canonical receipt selectors changed";

type ReceiptCopies = [[u8; LEN]; 3];

fn read_receipt_copies(file: &File, path: &Path) -> Result<ReceiptCopies> {
    let mut copies = [[0; LEN]; 3];
    for (bytes, at) in copies.iter_mut().zip(OFFSETS) {
        RawPositionedIo::SingleAttempt.read_at(file, bytes, at)
            .map_err(|source| io_error("read raw receipt selector copies", path, source))?;
    }
    Ok(copies)
}

/// Diagnostic bytes, not a recovery selection or a repair plan.
pub(super) struct ObservedReclaimReceipt {
    copies: ReceiptCopies,
    pub choice: Choice,
    pub invalid_copies: [bool; 3],
}

impl ObservedReclaimReceipt {
    pub(super) fn recheck(&self, file: &File, path: &Path) -> Result<()> {
        if read_receipt_copies(file, path)? != self.copies {
            return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
        }
        Ok(())
    }
}

/// An independent exact choice enables split observation. Do not apply
/// ordinary generation or witness rules: all valid copies must equal R1.
pub(super) fn observe_reclaim_receipt(
    file: &File,
    path: &Path,
    id: BlockStoreIdentity,
    expected: Option<super::IngestReclaimReceipt>,
) -> Result<ObservedReclaimReceipt> {
    let copies = read_receipt_copies(file, path)?;
    let decoded = copies.map(|bytes| Choice::decode(bytes, id));
    let choice = match expected {
        Some(expected) => Choice {
            generation: expected.generation,
            receipt: Some(ReceiptBirth { sequence: expected.birth, digest: expected.digest }),
            intent: None,
        },
        None => decoded[0].filter(|c| c.receipt.is_some() && c.intent.is_none())
            .ok_or_else(|| invalid("reclaim requires a settled nonempty receipt choice"))?,
    };
    let invalid_copies = decoded.map(|copy| copy.is_none());
    if expected.is_some() {
        if !decoded.contains(&Some(choice)) || decoded.into_iter().flatten().any(|copy| copy != choice) {
            return Err(invalid("reclaim receipt selectors differ from the independently expected choice"));
        }
    } else if decoded != [Some(choice); 3] {
        return Err(invalid("reclaim requires a settled nonempty receipt choice"));
    }
    Ok(ObservedReclaimReceipt { copies, choice, invalid_copies })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Selection {
    id: BlockStoreIdentity,
    choice: Choice,
    repair_mask: u8,
    intent_repair: Option<super::raw_receipt_wire::IntentRepair>,
    witnessed_suffix: Option<super::raw_receipt_wire::WitnessedSuffix>,
}

/// Exact, fully read copies for a narrow covered EOF restore. Holding this
/// evidence does not grant writes; the retained Pool checks the cover first.
pub(super) struct TornEofClear {
    copies: ReceiptCopies,
    slot: usize,
}

/// The witness write alone does not permit the bounded normal publication.
#[derive(Debug)]
pub(super) struct WrittenWitness {
    predecessor: Selection,
    next: Choice,
}

/// The caller has completed the prepare barrier and exact placement or
/// prefix checks. The matching witness has been read back, but neither
/// normal choice has changed yet.
#[derive(Debug)]
pub(super) struct PreparedActivation(WrittenWitness);

/// Constructed only after verifying all three durable copies of the choice.
struct VerifiedActivation {
    predecessor: Selection,
    next: Choice,
}

impl WrittenWitness {
    #[cfg(target_os = "linux")]
    pub(super) fn plan_hosted(predecessor: Selection, birth: ReceiptBirth) -> Result<Self> {
        if predecessor.needs_repair() || predecessor.intent().is_some() {
            return Err(invalid("hosted receipt requires a settled predecessor without intent"));
        }
        let next = predecessor.choice.successor(Some(birth))
            .ok_or_else(|| invalid("raw receipt selector generation exhausted"))?;
        Ok(Self { predecessor, next })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn hosted_barrier(&self, prepare: bool, full: bool, at: u64, zero: &[u8], path: &Path)
        -> Result<crate::host_io::Barrier>
    {
        let old = self.predecessor.hosted_predecessor();
        let new = self.hosted_successor();
        let [a, b, witness] = OFFSETS;
        let barrier = if prepare {
            crate::host_io::Barrier::prepare(&[(a, &old), (b, &old), (witness, &old), (at, zero)],
                &[(witness, &new)], &[(a, &old), (b, &old)])
        } else {
            let first = self.next.first_normal();
            crate::host_io::Barrier::select(&[(a, &old), (b, &old), (witness, &new)],
                &[(OFFSETS[first], &new), (OFFSETS[first ^ 1], &new)], &[(witness, &new)], full)
        };
        barrier.map_err(|error| io_error("seal hosted canonical barrier", path, error))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn hosted_successor(&self) -> [u8; LEN] { self.next.encode(self.predecessor.id) }

    /// Only after the protected selector barrier confirmed all three copies.
    #[cfg(target_os = "linux")]
    pub(super) fn accept_hosted(&self, selection: &mut Selection) -> Result<()> {
        selection.accept(VerifiedActivation { predecessor: self.predecessor, next: self.next })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn hosted_matches(&self, selection: Selection) -> bool {
        self.predecessor == selection
    }

    pub(super) fn write_witness(
        predecessor: Selection, file: &File, path: &Path, receipt: Option<ReceiptBirth>,
        write: RawPositionedIo,
    ) -> Result<Self> {
        let next = predecessor.choice.successor(receipt)
            .ok_or_else(|| invalid("raw receipt selector generation exhausted"))?;
        Self::stage(predecessor, file, path, next, write)
    }

    /// The caller has staged a complete frame at the proposed end and
    /// owns the same active span. The normal copies remain the predecessor
    /// until the caller syncs and verifies this exact prepared prefix.
    pub(super) fn write_intent_witness(
        predecessor: Selection, file: &File, path: &Path,
        intent: super::raw_receipt_wire::IntentBound,
    ) -> Result<Self> {
        let next = predecessor.choice.with_intent(intent)
            .ok_or_else(|| invalid("raw intent witness does not extend selected authority"))?;
        Self::stage(predecessor, file, path, next, RawPositionedIo::SingleAttempt)
    }

    fn stage(
        predecessor: Selection, file: &File, path: &Path, next: Choice, write: RawPositionedIo,
    ) -> Result<Self> {
        predecessor.verify_checkpoint_predecessor(file, path)?;
        Selection::write_choice(file, path, WITNESS, &next.encode(predecessor.id), write)?;
        Ok(Self { predecessor, next })
    }

    /// The caller must complete its prepare barrier before handing over
    /// this witness. This verifies bytes, not whether the device honored sync.
    pub(super) fn verify_prepared(self, file: &File, path: &Path) -> Result<PreparedActivation> {
        self.verify_witness(file, path)?;
        Ok(PreparedActivation(self))
    }

    fn verify_witness(&self, file: &File, path: &Path) -> Result<()> {
        Selection::verify_written_copy(file, path, WITNESS, &self.next.encode(self.predecessor.id))
    }

    fn execute(self, file: &File, path: &Path, prepared_barrier: bool) -> Result<VerifiedActivation> {
        let predecessor = self.predecessor;
        let bytes = self.next.encode(predecessor.id);
        let first = self.next.first_normal();
        if prepared_barrier {
            // Recheck the two live choices and witness before changing
            // either normal. Only serial recovery can use a lone witness.
            predecessor.verify_predecessor(file, path, 1 << WITNESS)?;
            self.verify_witness(file, path)?;
            Selection::write_choice(file, path, first, &bytes, RawPositionedIo::SingleAttempt)?;
            Selection::write_choice(file, path, first ^ 1, &bytes, RawPositionedIo::SingleAttempt)?;
            RawPositionedIo::SingleAttempt.sync_data(file)
                .map_err(|source| io_error("publish raw receipt selector", path, source))?;
        } else {
            // A general caller already sealed the receipt, but this witness
            // has not crossed a barrier. Keep the two ordered writes here.
            Selection::write_copy(file, path, first, &bytes)?;
            self.verify_witness(file, path)?;
            Selection::write_choice(file, path, first ^ 1, &bytes, RawPositionedIo::Recovery)?;
            Selection::sync_choices(file, path)?;
        }
        for slot in 0..OFFSETS.len() {
            Selection::verify_written_copy(file, path, slot, &bytes)?;
        }
        Ok(VerifiedActivation { predecessor, next: self.next })
    }
}

impl Selection {
    #[cfg(target_os = "linux")]
    pub(super) fn hosted_predecessor(self) -> [u8; LEN] { self.choice.encode(self.id) }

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
        Self::from_copies(id, copies, read_error, path)
    }

    /// Recovery can choose from surviving copies. A live repair must
    /// observe every slot and find the same choice and repair roster.
    #[cfg(target_os = "linux")]
    pub(super) fn verify_repair_choice(self, file: &File, path: &Path) -> Result<()> {
        let copies = read_receipt_copies(file, path)?.map(|bytes| Choice::decode(bytes, self.id));
        if Self::from_copies(self.id, copies, None, path)? != self {
            return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
        }
        Ok(())
    }

    fn from_copies(id: BlockStoreIdentity, copies: [Option<Choice>; OFFSETS.len()],
        read_error: Option<std::io::Error>, path: &Path,
    ) -> Result<Self> {
        let choice = select(&copies).copied().map_err(|error| match error {
            ChoiceError::Missing => match read_error {
                Some(source) => io_error("read raw receipt selector", path, source),
                None => invalid("no authenticated raw receipt selector"),
            },
            ChoiceError::NormalConflict => invalid("raw receipt selector copies disagree"),
            ChoiceError::WitnessConflict => {
                invalid("raw receipt witness disagrees with the selected birth")
            }
        })?;
        let intent_repair = super::raw_receipt_wire::IntentRepair::decode(&copies);
        let repair_mask = match intent_repair {
            Some(repair) if repair.selected == choice && repair.expected() == copies => {
                1 << repair.rewrite_slot
            }
            _ => copies.iter().enumerate().fold(0, |mask, (slot, copy)| {
                if *copy == Some(choice) { mask } else { mask | (1 << slot) }
            }),
        };
        let witnessed_suffix = super::raw_receipt_wire::witnessed_suffix(&copies);
        Ok(Self { id, choice, repair_mask, intent_repair, witnessed_suffix })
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

    pub(super) const fn intent(&self) -> Option<&super::raw_receipt_wire::IntentBound> {
        self.choice.intent.as_ref()
    }

    pub(super) const fn needs_repair(self) -> bool {
        self.repair_mask != 0
    }

    pub(super) fn witnessed_suffix(self) -> Option<super::raw_receipt_wire::WitnessedSuffix> {
        self.witnessed_suffix
    }

    // Writable repair only follows an admitted overwrite replay. The scan
    // verified its width before admitting this Store; append has no repair.
    pub(super) fn unselected_overwrite_stop(self, scan_end: u64) -> Option<u64> {
        self.witnessed_suffix?.provisional_stop(scan_end, true)
    }

    pub(super) const fn intent_repair(self) -> Option<super::raw_receipt_wire::IntentRepair> {
        self.intent_repair
    }

    /// Recognize only a damaged clear copy next to the exact selected old
    /// mate(s). A failed read or unknown damaged bytes are not a repair target.
    /// A second partial write during restore can leave any old/new byte mix.
    pub(super) fn observe_torn_eof_clear(self, file: &File, path: &Path) -> Result<Option<TornEofClear>> {
        if !self.needs_repair() || self.intent_repair.is_some() {
            return Ok(None);
        }
        let Some(bound) = self.choice.intent else { return Ok(None); };
        let Some(clear) = self.choice.after_intent_fold(bound.dataset, bound.coverage_digest()) else {
            return Ok(None);
        };
        let copies = read_receipt_copies(file, path)?;
        let old_bytes = self.choice.encode(self.id);
        let clear_bytes = clear.encode(self.id);
        let first = clear.first_normal();
        let slot = if copies[first ^ 1] == old_bytes && copies[first] == old_bytes {
            WITNESS
        } else if copies[first ^ 1] == old_bytes && copies[WITNESS] == clear_bytes {
            first
        } else {
            return Ok(None);
        };
        let damaged = copies[slot];
        if Choice::decode(damaged, self.id).is_some()
            || (0..LEN).any(|i| damaged[i] != old_bytes[i] && damaged[i] != clear_bytes[i])
        {
            return Ok(None);
        }
        Ok(Some(TornEofClear { copies, slot }))
    }

    /// Restore the single damaged copy to the already chosen bound. Preserve
    /// its intact normal mate and any clear witness throughout this barrier.
    pub(super) fn restore_torn_eof_clear(
        &mut self, file: &File, path: &Path, observed: TornEofClear,
    ) -> Result<()> {
        if read_receipt_copies(file, path)? != observed.copies {
            return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
        }
        let bytes = self.choice.encode(self.id);
        let io = RawPositionedIo::SingleAttempt;
        Self::write_choice(file, path, observed.slot, &bytes, io)?;
        io.sync_data(file).map_err(|source| io_error("sync restored EOF selector", path, source))?;
        let mut expected = observed.copies;
        expected[observed.slot] = bytes;
        if read_receipt_copies(file, path)? != expected {
            return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
        }
        let copies = expected.map(|bytes| Choice::decode(bytes, self.id));
        self.intent_repair = super::raw_receipt_wire::IntentRepair::decode(&copies);
        self.repair_mask = if observed.slot == WITNESS { 0 } else { 1 << WITNESS };
        self.witnessed_suffix = None;
        Ok(())
    }

    pub(super) fn repair_authenticated_intent(
        &mut self, file: &File, path: &Path,
        dataset: [u8; 16], root_tag: [u8; 32], coverage: [u8; 32],
        abandoned_stop: Option<u64>,
    ) -> Result<()> {
        let Some(repair) = self.intent_repair else { return Ok(()); };
        let bound = repair.next.intent.or(repair.old.intent)
            .ok_or_else(|| invalid("raw intent repair has no exact bound"))?;
        if bound.dataset != dataset
            || if repair.next.intent.is_none() {
                coverage != bound.coverage_digest()
            } else {
                root_tag != bound.base_root
            }
        {
            return Err(invalid("raw intent repair lacks the authenticated filesystem root"));
        }
        for (slot, expected) in repair.expected().into_iter().enumerate() {
            let bytes = expected.ok_or_else(|| invalid("incomplete raw intent repair roster"))?
                .encode(self.id);
            Self::verify_written_copy(file, path, slot, &bytes)?;
        }
        if let Some(stop) = abandoned_stop {
            const HEADER: usize = super::RECORD_HEADER_LEN;
            if self.unselected_overwrite_stop(u64::MAX) != Some(stop)
                || repair.rewrite_slot != WITNESS
            {
                return Err(invalid("raw intent repair has no exact abandoned overwrite"));
            }
            let io = RawPositionedIo::SingleAttempt;
            io.write_at(file, &[0; HEADER], stop)
                .map_err(|source| io_error("write abandoned filesystem intent stop", path, source))?;
            io.sync_data(file)
                .map_err(|source| io_error("sync abandoned filesystem intent stop", path, source))?;
            let mut observed = [0xff; HEADER];
            io.read_at(file, &mut observed, stop)
                .map_err(|source| io_error("read abandoned filesystem intent stop", path, source))?;
            if observed != [0; HEADER] {
                return Err(invalid("abandoned filesystem intent stop failed verification after sync"));
            }
        }
        let bytes = repair.selected.encode(self.id);
        Self::write_choice(file, path, repair.rewrite_slot, &bytes, RawPositionedIo::SingleAttempt)?;
        RawPositionedIo::SingleAttempt.sync_data(file)
            .map_err(|source| io_error("sync raw intent selector repair", path, source))?;
        for slot in 0..OFFSETS.len() {
            Self::verify_written_copy(file, path, slot, &bytes)?;
        }
        self.repair_mask = 0;
        self.intent_repair = None;
        self.witnessed_suffix = None;
        Ok(())
    }

    pub fn repair(&mut self, file: &File, path: &Path) -> Result<()> {
        if self.intent_repair.is_some() {
            return Err(invalid("raw intent selector repair requires filesystem admission"));
        }
        if !self.needs_repair() {
            return Ok(());
        }
        // Never overwrite the exact choice that authorized recovery. If
        // only one normal copy survived, keep it through the repair barrier.
        self.verify_predecessor(file, path, self.repair_mask)?;
        let bytes = self.choice.encode(self.id);
        for slot in 0..OFFSETS.len() {
            if self.repair_mask & (1 << slot) != 0 {
                Self::write_choice(file, path, slot, &bytes, RawPositionedIo::Recovery)?;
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
        let activation = WrittenWitness::write_witness(*self, file, path, receipt, RawPositionedIo::Recovery)?;
        self.accept(activation.execute(file, path, false)?)
    }

    pub(super) fn clear_folded_intent(
        &mut self, file: &File, path: &Path, dataset: [u8; 16], coverage: [u8; 32],
    ) -> Result<()> {
        let next = self.choice.after_intent_fold(dataset, coverage)
            .ok_or_else(|| invalid("raw intent clear does not match the held prefix"))?;
        self.repair(file, path)?;
        let written = WrittenWitness::stage(*self, file, path, next, RawPositionedIo::SingleAttempt)?;
        RawPositionedIo::SingleAttempt.sync_data(file)
            .map_err(|source| io_error("sync raw intent clear witness", path, source))?;
        let prepared = written.verify_prepared(file, path)?;
        self.activate_prepared(file, path, next.receipt, prepared)
    }

    pub(super) fn activate_prepared(
        &mut self, file: &File, path: &Path, receipt: Option<ReceiptBirth>, activation: PreparedActivation,
    ) -> Result<()> {
        let PreparedActivation(activation) = activation;
        if *self != activation.predecessor || activation.next.receipt != receipt {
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

    fn write_choice(
        file: &File, path: &Path, slot: usize, bytes: &[u8; LEN], write: RawPositionedIo,
    ) -> Result<()> {
        write.write_at(file, bytes, OFFSETS[slot])
            .map_err(|source| io_error("publish raw receipt selector", path, source))
    }

    fn sync_choices(file: &File, path: &Path) -> Result<()> {
        file.sync_data().map_err(|source| io_error("publish raw receipt selector", path, source))
    }

    fn write_copy(file: &File, path: &Path, slot: usize, bytes: &[u8; LEN]) -> Result<()> {
        Self::write_choice(file, path, slot, bytes, RawPositionedIo::Recovery)?;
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
    fn reclaim_receipt_refuses_short_reads_and_changed_invalid_bytes() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [1; 16], device_guid: [2; 16] };
        let expected = super::super::IngestReclaimReceipt { generation: 4, birth: 24, digest: [3; 32] };
        let choice = Choice {
            generation: expected.generation,
            receipt: Some(ReceiptBirth { sequence: expected.birth, digest: expected.digest }),
            intent: None,
        };
        Selection::overwrite_slot(file, 0, &choice.encode(id));
        file.write_all_at(&[0], OFFSETS[WITNESS]).unwrap();
        let inspect = || observe_reclaim_receipt(file, path, id, Some(expected));
        assert!(matches!(inspect(), Err(StoreError::Io {
            operation: "read raw receipt selector copies", ..
        })));
        file.set_len(OFFSETS[WITNESS] + LEN as u64).unwrap();
        let observed = inspect().unwrap();
        assert_eq!(observed.invalid_copies, [false, true, true]);
        file.write_all_at(&[0xff], OFFSETS[WITNESS]).unwrap();
        assert_eq!(inspect().unwrap().invalid_copies, observed.invalid_copies);
        assert!(matches!(observed.recheck(file, path), Err(StoreError::InvalidOptions {
            reason: CHECKPOINT_RECEIPT_SELECTION_CHANGED,
        })));
        Selection::overwrite_slot(file, 1, &Choice::EMPTY.encode(id));
        assert!(matches!(inspect(), Err(StoreError::InvalidOptions {
            reason: "reclaim receipt selectors differ from the independently expected choice",
        })));
    }

    #[test]
    fn filesystem_intent_repairs_require_exact_authority_and_unchanged_copies() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [1; 16], device_guid: [2; 16] };
        let old = Choice::EMPTY.successor(Some(ReceiptBirth { sequence: 24, digest: [3; 32] })).unwrap();
        let bound = super::super::raw_receipt_wire::IntentBound {
            dataset: [4; 16], base_root: [5; 32], span_generation: 1, span_digest: [0; 32],
            end: super::super::raw_receipt_wire::DATA_START + 8192, head_sequence: 27, prefix_digest: [6; 32],
        };
        let held = old.with_intent(bound).unwrap();
        let coverage = bound.coverage_digest();
        let clear = held.after_intent_fold(bound.dataset, coverage).unwrap();
        let copies = || [0, 1, WITNESS].map(|slot| Selection::read_slot(file, slot));
        for (prior, next, root, cover) in [(old, held, bound.base_root, [0; 32]), (held, clear, [7; 32], coverage)] {
            for selected in [false, true] {
                for slot in 0..OFFSETS.len() {
                    let write_next = slot == WITNESS || (selected && slot == next.first_normal());
                    Selection::overwrite_slot(file, slot, &if write_next { next } else { prior }.encode(id));
                }
                let before = copies();
                let mut recovered = Selection::recover(file, path, id).unwrap();
                assert!(recovered.intent_repair().is_some());
                assert!(recovered.repair(file, path).is_err());
                assert!(recovered.repair_authenticated_intent(file, path, [8; 16], root, cover, None).is_err());
                assert!(recovered.repair_authenticated_intent(file, path, bound.dataset, [8; 32], [8; 32], None).is_err());
                assert_eq!(copies(), before);
                Selection::overwrite_slot(file, WITNESS, &[0; LEN]);
                let changed = copies();
                assert!(recovered.repair_authenticated_intent(file, path, bound.dataset, root, cover, None).is_err());
                assert_eq!(copies(), changed);
                Selection::overwrite_slot(file, WITNESS, &before[WITNESS]);
                recovered.repair_authenticated_intent(file, path, bound.dataset, root, cover, None).unwrap();
                let choice = if selected { next } else { prior };
                assert_eq!(copies(), [choice.encode(id); 3]);
                assert_eq!(Selection::recover(file, path, id).unwrap(), recovered);
                assert_eq!(recovered.receipt(), old.receipt);
            }
        }
    }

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
        let verified = WrittenWitness::write_witness(predecessor, file, path, receipt, RawPositionedIo::Recovery).unwrap().execute(file, path, false).unwrap();
        assert_eq!(current, predecessor);
        assert_eq!(Selection::recover(file, path, id).unwrap().receipt(), receipt);

        let mut different_member = Selection { id: BlockStoreIdentity { device_guid: [4; 16], ..id }, ..predecessor };
        let mut different_choice = Selection { choice: Choice { generation: 1, receipt: None, intent: None }, ..predecessor };
        for other in [&mut different_member, &mut different_choice] {
            let original = *other;
            assert!(other.accept(VerifiedActivation { predecessor, next: verified.next }).is_err());
            assert_eq!(*other, original);
        }
        current.accept(verified).unwrap();
        assert_eq!(current, Selection::recover(file, path, id).unwrap());
        let selected = [Selection::read_slot(file, 0), Selection::read_slot(file, 1)];
        assert!(WrittenWitness::write_witness(predecessor, file, path, None, RawPositionedIo::Recovery).is_err());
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
        let activation = WrittenWitness::write_witness(current, file, path, Some(new), RawPositionedIo::SingleAttempt).unwrap();
        Selection::sync_choices(file, path).unwrap();
        let activation = activation.verify_prepared(file, path).unwrap();
        assert_eq!(reopen().receipt(), Some(old));
        let old_bytes = Selection::read_slot(file, 0);
        Selection::overwrite_slot(file, 0, &[0; LEN]);
        assert_eq!(reopen().receipt(), Some(old));
        Selection::overwrite_slot(file, 0, &old_bytes);
        assert!(current.activate_prepared(file, path, Some(old), activation).is_err());
        assert_eq!(reopen().receipt(), Some(old));
        reopen().repair(file, path).unwrap();

        let activation = WrittenWitness::write_witness(current, file, path, Some(new), RawPositionedIo::SingleAttempt).unwrap();
        Selection::sync_choices(file, path).unwrap();
        let activation = activation.verify_prepared(file, path).unwrap();
        current.activate_prepared(file, path, Some(new), activation).unwrap();
        for slot in 0..WITNESS {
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
        let next = Choice { generation: 1, receipt: Some(receipt), intent: None };
        let first = next.first_normal();
        Selection::write_copy(file, path, first, &next.encode(id)).unwrap();
        Selection::write_copy(file, path, first ^ 1, &next.encode(id)).unwrap();
        file.write_all_at(&[0; LEN], OFFSETS[first]).unwrap();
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
        let erase = |slot: usize| file.write_all_at(&[0; LEN], OFFSETS[slot]).unwrap();

        // The next generation writes slot 0 first; a failed write preserves 1.
        erase(0);
        assert_eq!(restore().receipt(), Some(old));
        restore().repair(file, path).unwrap();
        Selection::write_copy(file, path, 0, &Choice { generation: 2, receipt: Some(new), intent: None }.encode(id)).unwrap();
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
