// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io_error, BlockStoreIdentity, RawPositionedIo, Result, StoreError};
use super::raw_receipt_wire::{select, Choice, ChoiceError, LEN, OFFSETS, WITNESS};
pub(super) use super::raw_receipt_wire::ReceiptBirth;
use std::{fs::File, os::unix::fs::FileExt, path::Path};

pub(super) const CHECKPOINT_RECEIPT_SELECTION_CHANGED: &str =
    "raw checkpoint canonical receipt selectors changed";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Selection {
    id: BlockStoreIdentity,
    choice: Choice,
    repair_mask: u8,
    intent_repair: Option<super::raw_receipt_wire::IntentRepair>,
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

/// The exact normal writes have returned, but have not crossed a barrier.
/// Dropping this value cannot roll back either write.
struct WrittenNormals {
    witness: WrittenWitness,
    bytes: [u8; LEN],
}

/// Immutable inputs for the bounded normal-selector I/O. This is not a
/// live Store or authorization to install the new choice.
#[derive(Debug)]
pub(super) struct PreparedSelectorIo {
    pub(super) id: BlockStoreIdentity,
    pub(super) predecessor: Choice,
    pub(super) next: Choice,
}

/// Constructed only after verifying all three durable copies of the choice.
struct VerifiedActivation {
    predecessor: Selection,
    next: Choice,
}

impl WrittenWitness {
    pub(super) fn write_witness(
        predecessor: Selection, file: &File, path: &Path, receipt: Option<ReceiptBirth>,
        write: RawPositionedIo,
    ) -> Result<Self> {
        Self::plan(predecessor, receipt)?.write(file, path, write)
    }

    pub(super) fn plan(predecessor: Selection, receipt: Option<ReceiptBirth>) -> Result<Self> {
        let next = predecessor.choice.successor(receipt)
            .ok_or_else(|| invalid("raw receipt selector generation exhausted"))?;
        Ok(Self { predecessor, next })
    }

    fn write(self, file: &File, path: &Path, write: RawPositionedIo) -> Result<Self> {
        self.predecessor.verify_checkpoint_predecessor(file, path)?;
        Selection::write_choice(file, path, WITNESS, &self.next.encode(self.predecessor.id), write)?;
        Ok(self)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn hosted_plan(&self) -> PreparedSelectorIo {
        PreparedSelectorIo { id: self.predecessor.id, predecessor: self.predecessor.choice, next: self.next }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn verify_hosted_prepared(self, file: &File, path: &Path) -> Result<PreparedActivation> {
        self.predecessor.verify_predecessor(file, path, 1 << WITNESS)?;
        self.verify_prepared(file, path)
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
        Self { predecessor, next }.write(file, path, write)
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

    fn execute_serial(self, file: &File, path: &Path) -> Result<VerifiedActivation> {
        let bytes = self.next.encode(self.predecessor.id);
        let first = self.next.first_normal();
        // The general caller sealed the receipt, but not this witness.
        Selection::write_copy(file, path, first, &bytes)?;
        self.verify_witness(file, path)?;
        Selection::write_choice(file, path, first ^ 1, &bytes, RawPositionedIo::Recovery)?;
        Selection::sync_choices(file, path)?;
        self.verify_all(file, path, &bytes)
    }

    fn verify_all(self, file: &File, path: &Path, bytes: &[u8; LEN]) -> Result<VerifiedActivation> {
        verify_all_slots(file, path, bytes)?;
        Ok(VerifiedActivation { predecessor: self.predecessor, next: self.next })
    }
}

impl PreparedActivation {
    fn check_live(&self, live: &Selection, receipt: Option<ReceiptBirth>) -> Result<()> {
        if *live != self.0.predecessor || self.0.next.receipt != receipt {
            return Err(invalid(CHECKPOINT_RECEIPT_SELECTION_CHANGED));
        }
        Ok(())
    }

    fn write_normals(self, live: &Selection, file: &File, path: &Path, receipt: Option<ReceiptBirth>) -> Result<WrittenNormals> {
        self.check_live(live, receipt)?;
        let bytes = self.io().write_normals(file, path)?;
        Ok(WrittenNormals { witness: self.0, bytes })
    }

    fn io(&self) -> PreparedSelectorIo {
        PreparedSelectorIo {
            id: self.0.predecessor.id,
            predecessor: self.0.predecessor.choice,
            next: self.0.next,
        }
    }
}

impl PreparedSelectorIo {
    #[cfg(target_os = "linux")]
    pub(super) fn write_prepare_witness(&self, file: &File, path: &Path) -> Result<()> {
        let live = Selection { id: self.id, choice: self.predecessor, repair_mask: 0, intent_repair: None };
        live.verify_checkpoint_predecessor(file, path)?;
        Selection::write_choice(file, path, WITNESS, &self.next.encode(self.id), RawPositionedIo::SingleAttempt)
    }

    fn write_normals(&self, file: &File, path: &Path) -> Result<[u8; LEN]> {
        // Recheck the two live choices and witness before changing either
        // normal. Only serial recovery can use a lone witness.
        let live = Selection { id: self.id, choice: self.predecessor, repair_mask: 0, intent_repair: None };
        live.verify_predecessor(file, path, 1 << WITNESS)?;
        let bytes = self.next.encode(self.id);
        Selection::verify_written_copy(file, path, WITNESS, &bytes)?;
        let first = self.next.first_normal();
        #[cfg(all(target_os = "linux", feature = "root-sync-fault"))]
        super::replacement_cut_fixture::reach(super::replacement_cut_fixture::Boundary::BeforeFirstNormal);
        Selection::write_choice(file, path, first, &bytes, RawPositionedIo::SingleAttempt)?;
        #[cfg(all(target_os = "linux", feature = "root-sync-fault"))]
        super::replacement_cut_fixture::reach(super::replacement_cut_fixture::Boundary::BeforeSecondNormal);
        Selection::write_choice(file, path, first ^ 1, &bytes, RawPositionedIo::SingleAttempt)?;
        Ok(bytes)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn write_and_seal(&self, file: &File, path: &Path) -> Result<()> {
        let write = crate::pool::MappingPhase::start(true, "worker_selector_write");
        let bytes = self.write_normals(file, path)?;
        drop(write);
        let _seal = crate::pool::MappingPhase::start(true, "worker_selector_barrier_and_readback");
        seal_normal_writes(file, path, &bytes)
    }
}

fn verify_all_slots(file: &File, path: &Path, bytes: &[u8; LEN]) -> Result<()> {
    for slot in 0..OFFSETS.len() {
        Selection::verify_written_copy(file, path, slot, bytes)?;
    }
    Ok(())
}

fn seal_normal_writes(file: &File, path: &Path, bytes: &[u8; LEN]) -> Result<()> {
    RawPositionedIo::SingleAttempt.sync_data(file)
        .map_err(|source| io_error("publish raw receipt selector", path, source))?;
    verify_all_slots(file, path, bytes)
}

#[cfg(target_os = "linux")]
#[must_use]
#[derive(Debug)]
pub(super) struct PostedActivation {
    activation: PreparedActivation,
    pub(super) seal: super::host_selector::PendingSeal,
}

#[cfg(target_os = "linux")]
impl PostedActivation {
    pub(super) fn try_accept(&self, selection: &mut Selection, path: &Path) -> Result<bool> {
        match self.seal.try_finish().map_err(|source| io_error("receive hosted prepared selector seal", path, source))? {
            Some(()) => {
                let witness = &self.activation.0;
                selection.accept(VerifiedActivation { predecessor: witness.predecessor, next: witness.next })?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

impl WrittenNormals {
    fn seal(self, file: &File, path: &Path) -> Result<VerifiedActivation> {
        seal_normal_writes(file, path, &self.bytes)?;
        Ok(VerifiedActivation { predecessor: self.witness.predecessor, next: self.witness.next })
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
        Ok(Self { id, choice, repair_mask, intent_repair })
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

    pub(super) const fn intent_repair(self) -> Option<super::raw_receipt_wire::IntentRepair> {
        self.intent_repair
    }

    pub(super) fn repair_authenticated_intent(
        &mut self, file: &File, path: &Path,
        dataset: [u8; 16], root_tag: [u8; 32], coverage: [u8; 32],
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
        let bytes = repair.selected.encode(self.id);
        Self::write_choice(file, path, repair.rewrite_slot, &bytes, RawPositionedIo::SingleAttempt)?;
        RawPositionedIo::SingleAttempt.sync_data(file)
            .map_err(|source| io_error("sync raw intent selector repair", path, source))?;
        for slot in 0..OFFSETS.len() {
            Self::verify_written_copy(file, path, slot, &bytes)?;
        }
        self.repair_mask = 0;
        self.intent_repair = None;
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
        self.accept(activation.execute_serial(file, path)?)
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
        let written = activation.write_normals(self, file, path, receipt)?;
        self.accept(written.seal(file, path)?)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn post_prepared_host(
        &self, file: &File, path: &Path, receipt: Option<ReceiptBirth>, activation: PreparedActivation,
        host: &super::host_selector::HostSelector,
    ) -> Result<PostedActivation> {
        activation.check_live(self, receipt)?;
        let seal = host.submit(file, &activation.io())
            .map_err(|source| io_error("post hosted prepared selector seal", path, source))?;
        Ok(PostedActivation { activation, seal })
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
                assert!(recovered.repair_authenticated_intent(file, path, [8; 16], root, cover).is_err());
                assert!(recovered.repair_authenticated_intent(file, path, bound.dataset, [8; 32], [8; 32]).is_err());
                assert_eq!(copies(), before);
                Selection::overwrite_slot(file, WITNESS, &[0; LEN]);
                let changed = copies();
                assert!(recovered.repair_authenticated_intent(file, path, bound.dataset, root, cover).is_err());
                assert_eq!(copies(), changed);
                Selection::overwrite_slot(file, WITNESS, &before[WITNESS]);
                recovered.repair_authenticated_intent(file, path, bound.dataset, root, cover).unwrap();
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
        let verified = WrittenWitness::write_witness(predecessor, file, path, receipt, RawPositionedIo::Recovery).unwrap().execute_serial(file, path).unwrap();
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
    fn prepared_normals_need_barrier_and_all_readbacks_before_live_install() {
        let id = BlockStoreIdentity { pool_guid: [1; 16], device_guid: [2; 16] };
        let receipt = Some(ReceiptBirth { sequence: 24, digest: [3; 32] });
        for damage in (0..OFFSETS.len()).map(Some).chain([None]) {
            let disk = tempfile::NamedTempFile::new().unwrap();
            let file = disk.as_file();
            let path = disk.path();
            Selection::initialize(file, path, id).unwrap();
            let mut live = Selection::recover(file, path, id).unwrap();
            let predecessor = live;
            let witness = WrittenWitness::write_witness(live, file, path, receipt, RawPositionedIo::SingleAttempt).unwrap();
            RawPositionedIo::SingleAttempt.sync_data(file).unwrap();
            let prepared = witness.verify_prepared(file, path).unwrap();
            let written = prepared.write_normals(&live, file, path, receipt).unwrap();
            assert_eq!(live, predecessor);
            let expected = written.bytes;
            assert_eq!([0, 1, WITNESS].map(|slot| Selection::read_slot(file, slot)), [expected; 3]);
            if let Some(slot) = damage {
                Selection::overwrite_slot(file, slot, &[0; LEN]);
                assert!(written.seal(file, path).is_err());
                assert_eq!(live, predecessor);
                assert_eq!(Selection::read_slot(file, slot), [0; LEN]);
                continue;
            }
            let verified = written.seal(file, path).unwrap();
            assert_eq!(live, predecessor);
            live.accept(verified).unwrap();
            assert_eq!(live.receipt(), receipt);
            assert_eq!(Selection::recover(file, path, id).unwrap(), live);
        }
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
