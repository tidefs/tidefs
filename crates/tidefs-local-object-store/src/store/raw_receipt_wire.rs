// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Identity-bound receipt births and selector authority on ordinary raw media.
//! No file I/O, allocation, or fallback to append history. A selected birth
//! still requires exact verification against the recovered member inventory.

use super::blake3;

/// Immutable identity of one byte-addressable member of a labelled Pool.
///
/// Mutable topology, capacity, and layout stay in Pool label authority.  A
/// device can be grown, reordered, exported, or admitted to a later topology
/// without changing the incarnation of the object log stored on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BlockStoreIdentity {
    pub pool_guid: [u8; 16],
    pub device_guid: [u8; 16],
}

pub(crate) const ALIGN: u64 = 4096;
// The system-area end is also the start of the identity-bound Store header.
pub(crate) const FORMAT_OFFSET: u64 = 270_336;
pub(crate) const FORMAT_HEADER_LEN: u64 = 80;
pub(crate) const SPAN_SELECTOR: u64 = (FORMAT_OFFSET + FORMAT_HEADER_LEN).div_ceil(ALIGN) * ALIGN;
const SLOTS: [u64; 2] = [SPAN_SELECTOR + 2 * ALIGN, SPAN_SELECTOR + 3 * ALIGN];
pub(crate) const WITNESS: usize = 2;
pub(crate) const OFFSETS: [u64; 3] = [SLOTS[0], SLOTS[1], SLOTS[1] + ALIGN];
pub(crate) const DATA_START: u64 = OFFSETS[WITNESS] + ALIGN;
const RECEIPT_END: usize = 48;
const INTENT_LEN: usize = 136;
const BODY_LEN: usize = RECEIPT_END + INTENT_LEN;
pub(crate) const LEN: usize = BODY_LEN + 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReceiptBirth {
    pub sequence: u64,
    pub digest: [u8; 32],
}

pub(crate) const RECEIPT_BIRTH_CONTEXT: &str = "tidefs:raw-member:selected-receipt";

pub(crate) fn receipt_birth_transcript(
    mut feed: impl FnMut(&[u8]), sequence: u64, parent: u64, roster_prepared: bool, payload: &[u8],
) {
    feed(&sequence.to_le_bytes());
    feed(&parent.to_le_bytes());
    feed(&[u8::from(roster_prepared)]);
    feed(payload);
}

impl ReceiptBirth {
    pub fn from_record(sequence: u64, parent: u64, roster_prepared: bool, payload: &[u8]) -> Self {
        let mut hash = blake3::Hasher::new_derive_key(RECEIPT_BIRTH_CONTEXT);
        receipt_birth_transcript(|bytes| { hash.update(bytes); }, sequence, parent, roster_prepared, payload);
        Self {
            sequence,
            digest: *hash.finalize().as_bytes(),
        }
    }
}

/// Minimum verified prefix for the exact selected filesystem head. Its key is
/// derived from the dataset. `base_root` is the filesystem authentication tag,
/// not a Pool generation or the digest of the current receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct IntentBound {
    pub(crate) dataset: [u8; 16],
    pub(crate) base_root: [u8; 32],
    pub(crate) span_generation: u64,
    pub(crate) span_digest: [u8; 32],
    pub(crate) end: u64,
    pub(crate) head_sequence: u64,
    /// Ordered production identities of the selected data, entry, and head records.
    pub(crate) prefix_digest: [u8; 32],
}

pub(crate) const MAX_INTENT_ROWS: u64 = 32;
pub(crate) const OVERWRITE_INTENT_ENTRY_BYTES: u64 = 101;
pub(crate) const APPEND_INTENT_ENTRY_BYTES: u64 = 117;

/// The exact record lengths covered by the same raw selector. This only
/// decides raw framing size, not operation semantics or writer admission.
pub(crate) fn intent_entry_wire_width_at(slot: u64, previous: Option<u64>, next: u64) -> Option<usize> {
    match (slot, previous, next) {
        (0, None, OVERWRITE_INTENT_ENTRY_BYTES | APPEND_INTENT_ENTRY_BYTES) => Some(next as usize),
        (1..=31, Some(prior), OVERWRITE_INTENT_ENTRY_BYTES | APPEND_INTENT_ENTRY_BYTES)
            if prior == next => Some(next as usize),
        _ => None,
    }
}

pub(crate) fn intent_first_sequence(head: u64, count: u64) -> Option<u64> {
    if !(1..=MAX_INTENT_ROWS).contains(&count) {
        return None;
    }
    head.checked_sub(count * 3 - 1).filter(|first| *first != 0)
}

/// One fixed-format BLAKE3 chunk: no streaming tree frontier is needed on
/// the native stack. Production digests already include each exact key,
/// sequence, epoch, framing, and payload. The selector separately binds
/// the dataset, base, span and exact final head position and sequence.
#[inline(never)]
pub(crate) fn extend_intent_prefix(
    prior: [u8; 32], data: [u8; 32], entry: [u8; 32], head: [u8; 32],
) -> [u8; 32] {
    const DOMAIN: &[u8] = b"tidefs:ordinary:intent:ordered-record-triple";
    let mut bytes = [0; DOMAIN.len() + 128];
    bytes[..DOMAIN.len()].copy_from_slice(DOMAIN);
    let records = &mut bytes[DOMAIN.len()..];
    records[..32].copy_from_slice(&prior);
    records[32..64].copy_from_slice(&data);
    records[64..96].copy_from_slice(&entry);
    records[96..].copy_from_slice(&head);
    *blake3::hash(&bytes).as_bytes()
}

impl IntentBound {
    fn encode(self, bytes: &mut [u8]) {
        bytes[..16].copy_from_slice(&self.dataset);
        bytes[16..48].copy_from_slice(&self.base_root);
        bytes[48..56].copy_from_slice(&self.span_generation.to_le_bytes());
        bytes[56..88].copy_from_slice(&self.span_digest);
        bytes[88..96].copy_from_slice(&self.end.to_le_bytes());
        bytes[96..104].copy_from_slice(&self.head_sequence.to_le_bytes());
        bytes[104..].copy_from_slice(&self.prefix_digest);
    }

    fn decode(bytes: &[u8]) -> Self {
        Self {
            dataset: bytes[..16].try_into().unwrap(),
            base_root: bytes[16..48].try_into().unwrap(),
            span_generation: u64::from_le_bytes(bytes[48..56].try_into().unwrap()),
            span_digest: bytes[56..88].try_into().unwrap(),
            end: u64::from_le_bytes(bytes[88..96].try_into().unwrap()),
            head_sequence: u64::from_le_bytes(bytes[96..104].try_into().unwrap()),
            prefix_digest: bytes[104..].try_into().unwrap(),
        }
    }

    /// Exact physical window selected independently of the records. The
    /// obligation ends in this window, not in an old sealed span or at its
    /// beginning. A short scan must not be interpreted as encoded absence.
    pub(crate) fn fits_span(
        &self,
        generation: u64,
        digest: &[u8; 32],
        start: u64,
        end: u64,
        first_sequence: u64,
    ) -> bool {
        self.span_generation == generation
            && &self.span_digest == digest
            && (start < self.end && self.end <= end)
            && first_sequence <= self.head_sequence
    }

    /// Identity authenticated by the filesystem root that folded this
    /// prefix. Include the dataset, base root and exact media lifetime;
    /// using only the intent counter or generation would authorize reuse.
    pub(crate) fn coverage_digest(&self) -> [u8; 32] {
        let mut bytes = [0; INTENT_LEN];
        self.encode(&mut bytes);
        blake3::derive_key("tidefs:ordinary:folded-intent-bound", &bytes)
    }

    fn valid(self) -> bool {
        self.span_generation != 0
            && (self.span_generation == 1) == (self.span_digest == [0; 32])
            && self.end > DATA_START
            && self.head_sequence != 0
            && self.head_sequence != u64::MAX
            && self.prefix_digest != [0; 32]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Choice {
    pub generation: u64,
    pub receipt: Option<ReceiptBirth>,
    pub intent: Option<IntentBound>,
}

impl Choice {
    pub(crate) const EMPTY: Self = Self {
        generation: 0,
        receipt: None,
        intent: None,
    };

    pub(crate) fn successor(self, receipt: Option<ReceiptBirth>) -> Option<Self> {
        if receipt.is_none() && self.intent.is_some() {
            return None;
        }
        Some(Self {
            generation: self.generation.checked_add(1)?,
            receipt,
            intent: self.intent,
        })
    }

    /// The caller verified the currently selected filesystem's keyed
    /// coverage before presenting the exact bound identity here.
    pub(crate) fn after_intent_fold(self, dataset: [u8; 16], coverage: [u8; 32]) -> Option<Self> {
        let held = self.intent?;
        if held.dataset != dataset || coverage == [0; 32] || held.coverage_digest() != coverage {
            return None;
        }
        Some(Self { intent: None, ..self.successor(self.receipt)? })
    }

    pub(crate) fn with_intent(self, intent: IntentBound) -> Option<Self> {
        self.receipt?;
        if !intent.valid() {
            return None;
        }
        if let Some(old) = self.intent {
            if old.dataset != intent.dataset
                || old.base_root != intent.base_root
                || old.span_generation != intent.span_generation
                || old.span_digest != intent.span_digest
                || old.end >= intent.end
                || old.head_sequence >= intent.head_sequence
            {
                return None;
            }
        }
        Some(Self {
            intent: Some(intent),
            ..self.successor(self.receipt)?
        })
    }

    pub(crate) const fn first_normal(self) -> usize {
        (self.generation & 1) as usize
    }

    pub(crate) fn encode(self, id: BlockStoreIdentity) -> [u8; LEN] {
        let mut bytes = [0; LEN];
        bytes[..8].copy_from_slice(&self.generation.to_le_bytes());
        if let Some(birth) = self.receipt {
            bytes[8..16].copy_from_slice(&birth.sequence.to_le_bytes());
            bytes[16..48].copy_from_slice(&birth.digest);
        }
        if let Some(intent) = self.intent {
            intent.encode(&mut bytes[RECEIPT_END..BODY_LEN]);
        }
        let mut transcript = [0; 32 + BODY_LEN];
        transcript[..16].copy_from_slice(&id.pool_guid);
        transcript[16..32].copy_from_slice(&id.device_guid);
        transcript[32..].copy_from_slice(&bytes[..BODY_LEN]);
        let context = if self.intent.is_some() {
            "tidefs:raw-member:receipt-and-ordered-intent-choice"
        } else {
            "tidefs:raw-member:receipt-and-intent-choice"
        };
        let digest = blake3::derive_key(context, &transcript);
        bytes[BODY_LEN..].copy_from_slice(&digest);
        bytes
    }

    pub(crate) fn decode(bytes: [u8; LEN], id: BlockStoreIdentity) -> Option<Self> {
        let generation = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let sequence = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let intent_bytes = &bytes[RECEIPT_END..BODY_LEN];
        let intent = if intent_bytes.iter().all(|b| *b == 0) {
            None
        } else {
            let intent = IntentBound::decode(intent_bytes);
            if sequence == 0 || !intent.valid() {
                return None;
            }
            Some(intent)
        };
        let choice = Self {
            generation,
            intent,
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
pub(crate) enum ChoiceError {
    Missing,
    NormalConflict,
    WitnessConflict,
}

/// The two normal copies establish authority. A witness can recover an exact
/// birth only when neither normal copy authenticates. An incompatible valid
/// copy is a refusal, not an excuse to try an older birth.
pub(crate) fn select(copies: &[Option<Choice>; 3]) -> Result<&Choice, ChoiceError> {
    let [a, b, witness] = copies.each_ref().map(Option::as_ref);
    let choice = match (a, b) {
        (None, None) => witness.ok_or(ChoiceError::Missing)?,
        (Some(choice), None) | (None, Some(choice)) => choice,
        (Some(a), Some(b)) if a == b => a,
        (Some(a), Some(b)) if a.generation.checked_add(1) == Some(b.generation) => b,
        (Some(a), Some(b)) if b.generation.checked_add(1) == Some(a.generation) => a,
        (Some(_), Some(_)) => return Err(ChoiceError::NormalConflict),
    };
    if witness.is_some_and(|w| {
        w.generation.abs_diff(choice.generation) > 1
            || (w.generation == choice.generation && w != choice)
    }) {
        return Err(ChoiceError::WitnessConflict);
    }
    Ok(choice)
}

/// Only the admissible write order for a same-receipt intent change.
/// Both normals old means discard the prepared witness. One new normal
/// plus its witness means keep the verified successor. This does not
/// decide whether any selected prefix or covering root is valid on disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct IntentRepair {
    pub(crate) selected: Choice,
    pub(crate) old: Choice,
    pub(crate) next: Choice,
    pub(crate) rewrite_slot: usize,
}

impl IntentRepair {
    pub(crate) fn decode(copies: &[Option<Choice>; 3]) -> Option<Self> {
        let next = copies[WITNESS]?;
        let first = next.first_normal();
        let old = copies[first ^ 1]?;
        if next.receipt != old.receipt {
            return None;
        }
        let authorized = match next.intent {
            Some(bound) => old.with_intent(bound) == Some(next),
            None => old.intent.and_then(|bound| old.after_intent_fold(bound.dataset, bound.coverage_digest())) == Some(next),
        };
        if !authorized { return None; }
        let (selected, rewrite_slot) = match copies[first] {
            Some(choice) if choice == old => (old, WITNESS),
            Some(choice) if choice == next => (next, first ^ 1),
            _ => return None,
        };
        Some(Self { selected, old, next, rewrite_slot })
    }

    pub(crate) fn expected(self) -> [Option<Choice>; 3] {
        let mut copies = [Some(self.old), Some(self.old), Some(self.next)];
        copies[self.next.first_normal()] = Some(self.selected);
        copies
    }
}

/// A possible next row with both normals still old. This can bound a
/// provisional scan but cannot authorize using its result. The old prefix
/// must verify through the exact end and match the witnessed geometry at
/// its verified homogeneous row width. No width is encoded in the witness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WitnessedSuffix {
    old_end: u64,
    next_stop_end: u64,
}

impl WitnessedSuffix {
    pub(crate) fn accepts_width(self, width: u64, writable: bool) -> bool {
        if !(width == OVERWRITE_INTENT_ENTRY_BYTES || (width == APPEND_INTENT_ENTRY_BYTES && !writable)) {
            return false;
        }
        let overhead = super::record_wire::RECORD_HEADER_LEN_U64
            + 3 * super::record_wire::RECORD_OVERHEAD_BYTES + width + 8;
        self.next_stop_end.checked_sub(self.old_end)
            .and_then(|delta| delta.checked_sub(overhead))
            .is_some_and(|payload| (1..=4096).contains(&payload))
    }

    pub(crate) fn provisional_stop(self, scan_end: u64, writable: bool) -> Option<u64> {
        (self.next_stop_end <= scan_end
            && (self.accepts_width(OVERWRITE_INTENT_ENTRY_BYTES, writable)
                || self.accepts_width(APPEND_INTENT_ENTRY_BYTES, writable)))
            .then_some(self.old_end)
    }
}

#[inline(never)]
pub(crate) fn witnessed_suffix(copies: &[Option<Choice>; 3]) -> Option<WitnessedSuffix> {
    let [a, b, witness] = copies.each_ref().map(Option::as_ref);
    let (a, b, witness) = (a?, b?, witness?);
    if a != b || a.receipt != witness.receipt || a.generation.checked_add(1) != Some(witness.generation) {
        return None;
    }
    let old = a.intent.as_ref()?;
    let next = witness.intent.as_ref()?;
    let birth = a.receipt?;
    let next_stop_end = next.end.checked_add(super::record_wire::RECORD_HEADER_LEN_U64)?;
    let suffix = WitnessedSuffix { old_end: old.end, next_stop_end };
    (old.dataset == next.dataset && old.base_root == next.base_root
        && old.span_generation == next.span_generation && old.span_digest == next.span_digest
        && birth.sequence < old.head_sequence
        && old.head_sequence.checked_add(3) == Some(next.head_sequence)
        && (suffix.accepts_width(OVERWRITE_INTENT_ENTRY_BYTES, false)
            || suffix.accepts_width(APPEND_INTENT_ENTRY_BYTES, false)))
        .then_some(suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: BlockStoreIdentity = BlockStoreIdentity {
        pool_guid: [1; 16],
        device_guid: [2; 16],
    };
    #[test]
    fn ordered_prefix_sequence_window_is_exact_and_bounded() {
        assert_eq!(intent_first_sequence(5, 1), Some(3));
        assert_eq!(intent_first_sequence(98, MAX_INTENT_ROWS), Some(3));
        assert_eq!(intent_first_sequence(96, MAX_INTENT_ROWS), Some(1));
        for (head, count) in [(95, MAX_INTENT_ROWS), (2, 1), (10, 0), (999, MAX_INTENT_ROWS + 1)] {
            assert_eq!(intent_first_sequence(head, count), None);
        }
        let prefix = extend_intent_prefix([0; 32], [1; 32], [2; 32], [3; 32]);
        assert_ne!(prefix, extend_intent_prefix([0; 32], [2; 32], [1; 32], [3; 32]));
        assert_ne!(prefix, extend_intent_prefix([0; 32], [1; 32], [2; 32], [4; 32]));
        assert_ne!(prefix, extend_intent_prefix(prefix, [1; 32], [2; 32], [3; 32]));
    }

    const BOUND: IntentBound = IntentBound {
        dataset: [3; 16],
        base_root: [4; 32],
        span_generation: 1,
        span_digest: [0; 32],
        end: DATA_START + 224,
        head_sequence: 4,
        prefix_digest: [5; 32],
    };

    fn root() -> Choice {
        Choice::EMPTY
            .successor(Some(ReceiptBirth::from_record(2, 0, true, b"receipt")))
            .unwrap()
    }

    #[test]
    fn only_a_witnessed_adjacent_unselected_overwrite_can_close_the_scan() {
        let old = root().with_intent(BOUND).unwrap();
        let new_bound = IntentBound {
            end: BOUND.end + 3 * super::super::record_wire::RECORD_OVERHEAD_BYTES + 101 + 8 + 4096,
            head_sequence: BOUND.head_sequence + 3,
            prefix_digest: [8; 32],
            ..BOUND
        };
        let stage = |bound| old.with_intent(bound).unwrap();
        let next = stage(new_bound);
        let at = |witness| witnessed_suffix(&[Some(old), Some(old), witness])
            .and_then(|suffix| suffix.provisional_stop(u64::MAX, true));
        assert_eq!(at(Some(next)), Some(BOUND.end));
        for refused in [None, Some(old), Some(stage(IntentBound { head_sequence: 8, ..new_bound })),
            Some(stage(IntentBound { end: new_bound.end + 1, ..new_bound })),
            Some(Choice { intent: Some(IntentBound { dataset: [9; 16], ..new_bound }), ..next }),
            Some(Choice { intent: None, ..next }), Some(Choice { receipt: root().receipt.map(|r| ReceiptBirth { sequence: 6, ..r }), ..next }),
        ] {
            assert_eq!(at(refused), None);
        }
        assert_eq!(witnessed_suffix(&[Some(old), Some(next), Some(next)]), None);
        assert_eq!(witnessed_suffix(&[None, Some(old), Some(next)]), None);
        let covered_birth = Some(ReceiptBirth { sequence: BOUND.head_sequence + 1, digest: [9; 32] });
        let covered = Choice { receipt: covered_birth, ..old };
        let later = Choice { receipt: covered_birth, ..next };
        assert_eq!(witnessed_suffix(&[Some(covered), Some(covered), Some(later)]), None);
    }

    #[test]
    fn witnessed_eof_geometry_requires_verified_width_and_read_only() {
        let old = root().with_intent(BOUND).unwrap();
        for payload in [1, 4080, 4081, 4096] {
            let end = BOUND.end + 3 * super::super::record_wire::RECORD_OVERHEAD_BYTES + 117 + 8 + payload;
            let next = old.with_intent(IntentBound { end, head_sequence: BOUND.head_sequence + 3,
                prefix_digest: [8; 32], ..BOUND }).unwrap();
            let suffix = witnessed_suffix(&[Some(old), Some(old), Some(next)]).unwrap();
            assert_eq!(suffix.provisional_stop(end + 95, false), None);
            assert_eq!(suffix.provisional_stop(end + 96, false), Some(BOUND.end));
            assert!(suffix.accepts_width(117, false));
            assert!(!suffix.accepts_width(117, true));
            assert_eq!(suffix.accepts_width(101, false), payload <= 4080);
            assert!(!suffix.accepts_width(118, false));
        }
    }

    #[test]
    fn copies_bind_every_byte_and_member_identity() {
        let choice = root().with_intent(BOUND).unwrap();
        let bytes = choice.encode(ID);
        assert_eq!(Choice::decode(bytes, ID), Some(choice));
        assert!(Choice::decode(
            bytes,
            BlockStoreIdentity {
                device_guid: [3; 16],
                ..ID
            }
        )
        .is_none());
        for i in 0..LEN {
            let mut torn = bytes;
            torn[i] ^= 0x80;
            assert!(Choice::decode(torn, ID).is_none(), "byte {i}");
        }
        assert_eq!(
            Choice::decode(Choice::EMPTY.encode(ID), ID),
            Some(Choice::EMPTY)
        );
        assert!(Choice::decode([0; LEN], ID).is_none());
    }

    #[test]
    fn intent_selection_keeps_receipt_and_requires_same_strand() {
        let old = root();
        let selected = old.with_intent(BOUND).unwrap();
        assert_eq!(selected.receipt, old.receipt);
        assert_eq!(select(&[Some(old), Some(old), Some(selected)]).copied(), Ok(old));
        assert_eq!(
            select(&[Some(old), Some(selected), Some(selected)]).copied(),
            Ok(selected)
        );
        assert_eq!(select(&[Some(selected), None, Some(selected)]).copied(), Ok(selected));
        assert_eq!(select(&[None, Some(selected), Some(selected)]).copied(), Ok(selected));
        let other = old
            .with_intent(IntentBound {
                prefix_digest: [6; 32],
                ..BOUND
            })
            .unwrap();
        assert_eq!(
            select(&[Some(selected), Some(selected), Some(other)]).copied(),
            Err(ChoiceError::WitnessConflict)
        );
        let next = IntentBound {
            end: BOUND.end + 224,
            head_sequence: 7,
            prefix_digest: [7; 32],
            ..BOUND
        };
        assert!(Choice::EMPTY.with_intent(BOUND).is_none());
        assert!(selected.with_intent(BOUND).is_none());
        assert!(selected
            .with_intent(IntentBound {
                dataset: [6; 16],
                ..next
            })
            .is_none());
        assert!(selected
            .with_intent(IntentBound {
                base_root: [6; 32],
                ..next
            })
            .is_none());
        assert_eq!(selected.with_intent(next).unwrap().intent, Some(next));
        let receipt = ReceiptBirth::from_record(8, 2, true, b"new root");
        assert_eq!(
            selected.successor(Some(receipt)).unwrap().intent,
            Some(BOUND)
        );
    }

    #[test]
    fn intent_repair_only_accepts_publish_order_and_keeps_canonical_birth() {
        let empty = root();
        let held = empty.with_intent(BOUND).unwrap();
        let cleared = held.after_intent_fold(BOUND.dataset, BOUND.coverage_digest()).unwrap();
        for (old, next) in [(empty, held), (held, cleared)] {
            let witness = [Some(old), Some(old), Some(next)];
            let repair = IntentRepair::decode(&witness).unwrap();
            assert_eq!(repair.expected(), witness);
            assert_eq!(repair.selected, old);
            assert_eq!(repair.rewrite_slot, WITNESS);
            let mut first = witness;
            first[next.first_normal()] = Some(next);
            let repair = IntentRepair::decode(&first).unwrap();
            assert_eq!(repair.expected(), first);
            assert_eq!(repair.selected, next);
            assert_eq!(repair.rewrite_slot, next.first_normal() ^ 1);
            let mut wrong = witness;
            wrong[next.first_normal() ^ 1] = Some(next);
            assert!(IntentRepair::decode(&wrong).is_none());
            assert!(IntentRepair::decode(&[Some(next); 3]).is_none());
        }
    }

    #[test]
    fn intent_coverage_binds_the_entire_obligation() {
        let digest = BOUND.coverage_digest();
        assert_ne!(digest, [0; 32]);
        let held = root().with_intent(BOUND).unwrap();
        let cleared = held.after_intent_fold(BOUND.dataset, digest).unwrap();
        assert_eq!(cleared.intent, None);
        assert_eq!(cleared.receipt, held.receipt);
        assert_eq!(select(&[Some(held), Some(held), Some(cleared)]).copied(), Ok(held));
        assert_eq!(select(&[Some(held), Some(cleared), Some(cleared)]).copied(), Ok(cleared));
        assert!(held.after_intent_fold([99; 16], digest).is_none());
        for changed in [
            IntentBound { dataset: [13; 16], ..BOUND },
            IntentBound { base_root: [12; 32], ..BOUND },
            IntentBound { span_generation: 2, ..BOUND },
            IntentBound { span_digest: [11; 32], ..BOUND },
            IntentBound { end: BOUND.end + 1, ..BOUND },
            IntentBound { head_sequence: BOUND.head_sequence + 1, ..BOUND },
            IntentBound { prefix_digest: [10; 32], ..BOUND },
        ] {
            assert_ne!(changed.coverage_digest(), digest);
            assert!(held.after_intent_fold(BOUND.dataset, changed.coverage_digest()).is_none());
        }
    }

    #[test]
    fn required_end_is_in_the_exact_active_span() {
        assert!(BOUND.fits_span(1, &[0; 32], DATA_START, BOUND.end, 1));
        assert!(!BOUND.fits_span(2, &[0; 32], DATA_START, BOUND.end, 1));
        assert!(!BOUND.fits_span(1, &[6; 32], DATA_START, BOUND.end, 1));
        assert!(!BOUND.fits_span(1, &[0; 32], BOUND.end, BOUND.end + 1, 1));
        assert!(!BOUND.fits_span(1, &[0; 32], DATA_START, BOUND.end - 1, 1));
        assert!(!BOUND.fits_span(1, &[0; 32], DATA_START, BOUND.end, BOUND.head_sequence + 1));
    }

    #[test]
    fn receipt_and_intent_checks_are_not_interchangeable() {
        let old = root();
        let malformed = Choice {
            intent: Some(IntentBound {
                span_generation: 0,
                ..BOUND
            }),
            ..old
        };
        assert!(Choice::decode(malformed.encode(ID), ID).is_none());
        let no_receipt = Choice {
            receipt: None,
            intent: Some(BOUND),
            ..old
        };
        assert!(Choice::decode(no_receipt.encode(ID), ID).is_none());
        // Recreate the retired 80-byte selector. Its checked bytes must not
        // turn into an encoded empty obligation in the current decoder.
        let mut bytes = old.encode(ID);
        let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:canonical-receipt-choice");
        hash.update(&ID.pool_guid);
        hash.update(&ID.device_guid);
        hash.update(&bytes[..RECEIPT_END]);
        bytes[RECEIPT_END..80].copy_from_slice(hash.finalize().as_bytes());
        bytes[80..].fill(0);
        assert!(Choice::decode(bytes, ID).is_none());
    }
}
