// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Current Store index and checked immutable objects on the held member.
use super::{
    blake3, dirty, placement, pool_keys_wire,
    raw_inventory_wire::Row,
    raw_receipt_wire::IntentBound,
    receipt::{corrupt, read_checked_envelope, read_plain, read_selected_window, PlainFrame, RecordEnvelope},
    record_wire::{self, CheckedRecordRange, Header, RecordKind, RECORD_HEADER_LEN},
    unsupported, Member,
};
use kernel::{
    alloc::KBox,
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

pub(crate) use super::raw_inventory_wire::NATIVE_MAX_RECORDS as MAX_RECORDS;

// Use constant stack scratch instead of generic small-sort arrays whose
// stack size scales with the element type.
#[inline(never)]
pub(crate) fn sort<T>(items: &mut [T], less: impl Fn(&T, &T) -> bool) {
    let sift = |items: &mut [T], mut pos: usize, end: usize| {
        while pos < end / 2 {
            let mut child = pos * 2 + 1;
            if child + 1 < end && less(&items[child], &items[child + 1]) {
                child += 1;
            }
            if !less(&items[pos], &items[child]) {
                break;
            }
            items.swap(pos, child);
            pos = child;
        }
    };
    for i in (0..items.len() / 2).rev() {
        sift(items, i, items.len());
    }
    for end in (1..items.len()).rev() {
        items.swap(0, end);
        sift(items, 0, end);
    }
}

pub(crate) struct Entry {
    key: [u8; 32],
    sequence: u64,
    at: u64,
    len: u64,
    checksum: u64,
    live: bool,
}

pub(crate) type IndexNode = RBTreeNode<[u8; 32], Entry>;

pub(crate) struct Index(KVVec<Entry>, RBTree<[u8; 32], Entry>);
impl Index {
    pub(crate) fn new() -> Self {
        Self(KVVec::new(), RBTree::new())
    }

    pub(crate) fn push(&mut self, record: Header, at: u64) -> Result<()> {
        if self.0.len() == MAX_RECORDS {
            return Err(unsupported());
        }
        Ok(self.0.push(Self::entry(record, at), GFP_KERNEL)?)
    }

    fn entry(record: Header, at: u64) -> Entry {
        Entry {
            key: record.key,
            sequence: record.sequence,
            at,
            len: record.payload_len,
            checksum: record.payload_checksum,
            live: record.kind == RecordKind::Put,
        }
    }

    // Reserve all nodes before the first lower write. The ordered worker
    // installs them without further I/O or allocation after confirmation.
    pub(crate) fn stage(record: Header, at: u64) -> Result<IndexNode> {
        Ok(RBTreeNode::new(
            record.key,
            Self::entry(record, at),
            GFP_KERNEL,
        )?)
    }

    pub(crate) fn install(&mut self, node: IndexNode) {
        drop(self.1.insert(node));
    }

    pub(crate) fn push_current(&mut self, row: &Row) -> Result<()> {
        if self.0.len() == MAX_RECORDS {
            return Err(unsupported());
        }
        Ok(self.0.push(
            Entry {
                key: row.key,
                sequence: row.sequence,
                at: row.start,
                len: row.len,
                checksum: row.checksum,
                live: true,
            },
            GFP_KERNEL,
        )?)
    }

    pub(crate) fn seal(&mut self) {
        sort(self.0.as_mut_slice(), |a, b| {
            (&a.key, a.sequence) < (&b.key, b.sequence)
        });
    }

    pub(crate) fn has_pending_deletions(&self) -> bool {
        let prefix = b"TFSPDEL1";
        let first = self.0.partition_point(|entry| &entry.key[..8] < prefix);
        let rows = &self.0[first..];
        for (i, entry) in rows.iter().enumerate() {
            if !entry.key.starts_with(prefix) {
                break;
            }
            if rows.get(i + 1).is_none_or(|next| next.key != entry.key) && entry.live {
                return true;
            }
        }
        false
    }

    pub(crate) fn contains(&self, key: [u8; 32]) -> bool {
        self.last(key).is_some()
    }

    pub(crate) fn sequence(&self, key: [u8; 32]) -> Option<u64> {
        self.last(key).map(|entry| entry.sequence)
    }

    /// Check vacancy in the exact inventoried prefix before a prepared
    /// append. Only used on cold, sealed indexes, before any runtime edits.
    pub(crate) fn contains_before(&self, key: [u8; 32], before: u64) -> bool {
        let n = self
            .0
            .partition_point(|entry| (entry.key, entry.sequence) < (key, before));
        n.checked_sub(1)
            .and_then(|i| self.0.get(i))
            .is_some_and(|entry| entry.key == key && entry.live)
    }

    fn last(&self, key: [u8; 32]) -> Option<&Entry> {
        if let Some(hit) = self.1.get(&key) {
            return hit.live.then_some(hit);
        }
        let n = self.0.partition_point(|entry| entry.key <= key);
        let hit = self.0.get(n.checked_sub(1)?)?;
        (hit.key == key && hit.live).then_some(hit)
    }

    pub(crate) fn current(
        &self,
        member: &Member,
        end: u64,
        receipt: [u8; 32],
        key: [u8; 32],
    ) -> Result<Option<(Header, CheckedRecordRange)>> {
        self.locate_entry(member, end, receipt, self.last(key))
    }

    pub(crate) fn selected_intent(
        &self, member: &Member, receipt: [u8; 32], bound: &IntentBound, key: [u8; 32],
    ) -> Result<Option<(Header, CheckedRecordRange)>> {
        self.locate_entry(member, bound.end, receipt, self.at_or_before(key, bound.head_sequence))
    }

    fn at_or_before(&self, key: [u8; 32], sequence: u64) -> Option<&Entry> {
        if let Some(entry) = self.1.get(&key) {
            if entry.sequence <= sequence {
                return entry.live.then_some(entry);
            }
        }
        let n = self.0.partition_point(|entry| (entry.key, entry.sequence) <= (key, sequence));
        let hit = self.0.get(n.checked_sub(1)?)?;
        (hit.key == key && hit.live).then_some(hit)
    }

    fn locate_entry(
        &self,
        member: &Member,
        end: u64,
        receipt: [u8; 32],
        entry: Option<&Entry>,
    ) -> Result<Option<(Header, CheckedRecordRange)>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let key = entry.key;
        let mut bytes = [0; RECORD_HEADER_LEN];
        member.read_exact(entry.at, &mut bytes)?;
        let record = record_wire::decode_header(&bytes, || Some(receipt))
            .ok()
            .filter(|r| {
                r.kind == RecordKind::Put
                    && r.key == key
                    && r.sequence == entry.sequence
                    && r.format_version == record_wire::RECORD_FORMAT_VERSION
                    && r.payload_len == entry.len
                    && r.payload_checksum == entry.checksum
            })
            .ok_or_else(|| corrupt(entry.at, "indexed record identity changed"))?;
        let range =
            record_wire::checked_record_range(record.format_version, record.payload_len, entry.at)
                .filter(|range| range.end_offset <= end)
                .ok_or_else(dirty)?;
        Ok(Some((record, range)))
    }
}

pub(crate) struct Objects<'a> {
    pub(crate) index: &'a Index,
    pub(crate) intent: Option<&'a IntentBound>,
    pub(crate) member: &'a Member,
    pub(crate) end: u64,
    pub(crate) canonical_receipt_key: [u8; 32],
    pub(crate) device: [u8; 16],
    pub(crate) epoch: u64,
    pub(crate) reserved: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Object {
    record: Header,
    range: CheckedRecordRange,
    digest: [u8; 32],
    generation: Option<u64>,
}

/// A read-only object whose exact body and record envelope passed admission.
/// The member stays held by the immutable view that owns this evidence.
pub(crate) struct SelectedObject {
    at: u64,
    frame: PlainFrame,
    digest: [u8; 32],
    envelope: RecordEnvelope,
    reference: Option<KVVec<u8>>,
}

pub(crate) struct AdmittedObject {
    body: KVVec<u8>,
    checked: KBox<SelectedObject>,
}

impl AdmittedObject {
    #[allow(dead_code)] // Only clean block admission retains comparison bytes.
    pub(crate) fn keep_reference(mut self, remaining: &mut Option<usize>) -> KBox<SelectedObject> {
        if let Some(left) = remaining {
            let charge = self.body.capacity().next_multiple_of(kernel::page::PAGE_SIZE);
            *remaining = left.checked_sub(charge);
            if remaining.is_some() {
                self.checked.reference = Some(self.body);
            }
        }
        self.checked
    }
}

impl SelectedObject {
    #[allow(dead_code)] // Only block admission can retain comparison bytes.
    pub(crate) fn discard_reference(&mut self) {
        self.reference = None;
    }

    pub(crate) fn frame_len(&self) -> usize {
        self.frame.len()
    }

    #[inline(never)]
    pub(crate) fn with_body<T>(
        &self, member: &Member, workspace: Option<&mut [u8]>, with: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        let mut temporary;
        let workspace = match workspace {
            Some(held) => held,
            None => {
                temporary = KVVec::from_elem(0u8, self.frame_len(), GFP_KERNEL)?;
                &mut temporary
            }
        };
        let body = self.envelope.selected_body(member, self.frame, workspace)?;
        let exact = match &self.reference {
            Some(reference) => body == reference.as_slice(),
            None => *blake3::hash_with_leaf_batches(body, read_leaves).as_bytes() == self.digest,
        };
        if !exact {
            return Err(corrupt(self.at, "selected object body changed"));
        }
        with(body)
    }
}

fn read_leaves(data: &blake3::ChunkBatch, counter: u64, out: &mut blake3::LeafBatch) -> bool {
    unsafe extern "C" {
        fn tidefs_blake3_read_leaves(data: *const u8, counter: u64, out: *mut [u32; 8]) -> bool;
    }
    // SAFETY: data covers eight full chunks, and out has room for all eight
    // disjoint chaining values. The C wrapper owns the CPU-state checks.
    unsafe { tidefs_blake3_read_leaves(data.as_ptr(), counter, out.as_mut_ptr()) }
}

impl Object {
    pub(crate) fn payload_offset(&self) -> u64 {
        self.range.payload_offset
    }

    pub(crate) fn payload_len(&self) -> u64 {
        self.record.payload_len
    }

    pub(crate) fn from_checked_frame(
        record: Header,
        range: CheckedRecordRange,
        digest: [u8; 32],
    ) -> Self {
        Self {
            record,
            range,
            digest,
            generation: None,
        }
    }

    #[inline(never)]
    pub(crate) fn read(&self, member: &Member, max: usize) -> Result<KVVec<u8>> {
        let bytes = read_plain(member, self.record, self.range, max)?;
        self.verify_body(&bytes)?;
        Ok(bytes)
    }

    #[inline(never)]
    pub(crate) fn select(
        &self, member: &Member, max: usize,
    ) -> Result<AdmittedObject> {
        let (body, envelope) = read_checked_envelope(member, self.record, self.range, max)?;
        self.verify_body(&body)?;
        let checked = self.checked_selection(envelope, PlainFrame::new(self.range, body.len())?)?;
        Ok(AdmittedObject { body, checked })
    }

    /// VFS admits the chunk but retains only its selected descriptor.
    #[inline(never)]
    pub(crate) fn select_for_vfs(
        &self, member: &Member, max: usize, window_max: usize,
        check: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<KBox<SelectedObject>> {
        if self.payload_len() <= window_max.min(max) as u64 {
            if let Some((frame, envelope, layout)) =
                read_selected_window(member, self.record, self.range, max)?
            {
                let body = layout.body(&frame);
                self.verify_body(body)?;
                let checked = self.checked_selection(envelope, layout)?;
                check(body)?;
                return Ok(checked);
            }
        }
        let admitted = self.select(member, max)?;
        check(&admitted.body)?;
        Ok(admitted.checked)
    }

    fn checked_selection(
        &self, envelope: RecordEnvelope, frame: PlainFrame,
    ) -> Result<KBox<SelectedObject>> {
        Ok(KBox::new(SelectedObject {
            at: self.range.payload_offset,
            frame,
            digest: self.digest,
            envelope,
            reference: None,
        }, GFP_KERNEL)?)
    }

    fn verify_body(&self, body: &[u8]) -> Result<()> {
        if *blake3::hash(body).as_bytes() != self.digest {
            return Err(corrupt(
                self.range.payload_offset,
                "referenced immutable object digest mismatch",
            ));
        }
        Ok(())
    }
}

impl Objects<'_> {
    pub(crate) fn read_raw_optional(&self, key: [u8; 32], max: usize) -> Result<Option<KVVec<u8>>> {
        if key == self.canonical_receipt_key {
            return Err(dirty());
        }
        self.index
            .current(self.member, self.end, self.canonical_receipt_key, key)?
            .map(|(record, range)| read_plain(self.member, record, range, max))
            .transpose()
    }

    /// Read a dependency as of the selected head birth, not the current
    /// latest value for the same key. The semantic decoder still validates
    /// payload, root and inode identities. The exact head is checked during
    /// admission before the view is handed to the filesystem carrier.
    pub(crate) fn read_raw_for_intent(
        &self,
        dataset: [u8; 16],
        key: [u8; 32],
        max: usize,
    ) -> Result<Option<KVVec<u8>>> {
        if key == self.canonical_receipt_key {
            return Err(dirty());
        }
        let Some(bound) = self.intent.filter(|bound| bound.dataset == dataset) else {
            return Ok(None);
        };
        let entry = self.index.at_or_before(key, bound.head_sequence);
        self.index
            .locate_entry(self.member, bound.end, self.canonical_receipt_key, entry)?
            .map(|(record, range)| read_plain(self.member, record, range, max))
            .transpose()
    }

    /// The caller still has to bind this exact current payload to an
    /// authenticated graph edge. A receipt proves placement, not membership.
    pub(crate) fn read_receipted(&self, key: [u8; 32], max: usize) -> Result<KVVec<u8>> {
        self.read_receipted_at(key, max, None)
    }

    pub(crate) fn read_receipted_at(
        &self,
        key: [u8; 32],
        max: usize,
        generation: Option<u64>,
    ) -> Result<KVVec<u8>> {
        self.locate_receipted_at(key, generation)?
            .read(self.member, max)
    }

    pub(crate) fn locate_receipted_at(
        &self,
        key: [u8; 32],
        generation: Option<u64>,
    ) -> Result<Object> {
        self.locate_impl(key, None, true, generation)
    }

    #[inline(never)]
    pub(crate) fn locate(
        &self,
        key: [u8; 32],
        digest: [u8; 32],
        require_receipt: bool,
    ) -> Result<Object> {
        self.locate_impl(key, Some(digest), require_receipt, None)
    }

    #[inline(never)]
    fn locate_impl(
        &self,
        key: [u8; 32],
        expected: Option<[u8; 32]>,
        require_receipt: bool,
        generation: Option<u64>,
    ) -> Result<Object> {
        let receipt_key = pool_keys_wire::placement_receipt_key(key);
        if key == self.canonical_receipt_key
            || receipt_key == self.canonical_receipt_key
            || key == receipt_key
        {
            return Err(dirty());
        }
        let (record, range) = self
            .index
            .current(self.member, self.end, self.canonical_receipt_key, key)?
            .ok_or_else(|| corrupt(self.end, "missing referenced immutable object"))?;
        let (digest, generation) = if let Some((receipt, placement)) = self.index.current(
            self.member,
            self.end,
            self.canonical_receipt_key,
            receipt_key,
        )? {
            // V3 singleton receipt is fixed-size. The world around this
            // export cannot choose a replica or repair a missing payload.
            let wire = read_plain(
                self.member,
                receipt,
                placement,
                placement::SINGLETON_V3_BYTES,
            )?;
            placement::decode(wire.as_slice(), key, self.device, self.epoch, self.reserved)
                .filter(|a| {
                    expected.is_none_or(|digest| a.digest == digest)
                        && a.len == record.payload_len
                        && generation.is_none_or(|g| g == a.generation)
                })
                .ok_or_else(|| {
                    corrupt(
                        placement.payload_offset,
                        "placement disagrees with immutable object reference",
                    )
                })
                .map(|authority| (authority.digest, Some(authority.generation)))?
        } else if require_receipt {
            return Err(corrupt(
                self.end,
                "missing placement receipt for referenced object",
            ));
        } else {
            (expected.ok_or_else(dirty)?, None)
        };
        // Ordinary Pool reads also allow an absent conventional receipt.
        // Still require the active raw record, verified framing and the full
        // caller's expected digest. A present invalid receipt never falls back.
        Ok(Object {
            record,
            range,
            digest,
            generation,
        })
    }
}
