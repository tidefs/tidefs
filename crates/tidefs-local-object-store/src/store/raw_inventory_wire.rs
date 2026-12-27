// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Allocation-free decoding of the raw Store's selected inventory.
//! Callers verify the descriptor's payload digest first and check global
//! uniqueness of births and disjointness of ranges before using any row.

use super::raw_receipt_wire::DATA_START;
use core::ops::Range;

// Admission limits of the shared native ordinary Store reader.
pub(crate) const NATIVE_MAX_RECORDS: usize = 65_536;
pub(crate) const NATIVE_MAX_INVENTORY_BYTES: usize = 5 * 1024 * 1024;
pub(crate) const MAX_DETACHED_FRAME_BYTES: u64 = 512 * 1024;

// These are the Store's fixed raw authority names, not prefixes.
// The userspace parity test also checks the Store's originating names.
const DETACHED_INTERNAL_NAMES: [&[u8]; 9] = [
    b"tidefs-committed-root", b"tidefs-reclaim-queue", b"tidefs-reclaim-queue-entries",
    b"tidefs-dead-object-reclaim-queue", b"tidefs-reclaim-receipts", b"tidefs-snapshot-extent-pins",
    b"tidefs-filesystem-reclaim-queue-v1", b"tidefs-compaction-publish-manifest",
    b"tidefs-physical-lifetime-sequence-high-water-v1",
];

pub(crate) struct DetachedNames {
    root: [u8; 32],
    receipt: [u8; 32],
    internal: [[u8; 32]; DETACHED_INTERNAL_NAMES.len()],
}

impl DetachedNames {
    pub(crate) fn new(root: [u8; 32], receipt: [u8; 32]) -> Self {
        Self { root, receipt, internal: DETACHED_INTERNAL_NAMES.map(super::pool_keys_wire::raw_name_key) }
    }

    pub(crate) fn allows(&self, key: [u8; 32]) -> bool {
        use super::pool_keys_wire::{POOL_PLACEMENT_RECEIPT_KEY_PREFIX, POOL_RECEIPT_GENERATION_HIGH_WATER_KEY_PREFIX, REBAKE_ATTEMPT_KEY};
        let prefix: [u8; 8] = key[..8].try_into().unwrap();
        key != self.root && key != self.receipt && (prefix == POOL_PLACEMENT_RECEIPT_KEY_PREFIX
            || (![ *b"TFSPSHRD", POOL_RECEIPT_GENERATION_HIGH_WATER_KEY_PREFIX,
                *b"TFSPDEL1", *b"TFSCMPCT", *b"TFSRQE1\0" ].contains(&prefix)
                && key != REBAKE_ATTEMPT_KEY && !self.internal.contains(&key)))
    }
}

pub(crate) const HEADER: usize = 17;
pub(crate) const OMISSION_ENTRY: usize = 64;

#[derive(Clone, Copy)]
pub(crate) struct Layout {
    pub(crate) address_bytes: usize,
}

impl Layout {
    pub(crate) fn for_member(device_end: u64) -> Self {
        let address_bytes = ((u64::BITS - device_end.leading_zeros()) as usize)
            .div_ceil(8)
            .max(1);
        Self { address_bytes }
    }

    pub(crate) const fn row_bytes(self) -> usize {
        32 + 2 * self.address_bytes + 8 + 8 + 1
    }

    pub(crate) fn encode_row(self, row: &Row, out: &mut [u8]) -> Option<()> {
        if out.len() != self.row_bytes() {
            return None;
        }
        let fields = [row.start.to_le_bytes(), row.len.to_le_bytes()];
        if fields
            .iter()
            .any(|field| field[self.address_bytes..].iter().any(|byte| *byte != 0))
        {
            return None;
        }
        out[..32].copy_from_slice(&row.key);
        let mut at = 32;
        for field in fields {
            out[at..at + self.address_bytes].copy_from_slice(&field[..self.address_bytes]);
            at += self.address_bytes;
        }
        out[at..at + 8].copy_from_slice(&row.sequence.to_le_bytes());
        out[at + 8..at + 16].copy_from_slice(&row.checksum.to_le_bytes());
        out[at + 16] = match row.kind {
            Kind::Historical => 0,
            Kind::Current => 1,
            Kind::Retired => 2,
        };
        Some(())
    }

    pub(crate) fn header(self, next: u64, omissions: u64) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        bytes[..8].copy_from_slice(&next.to_le_bytes());
        bytes[8..16].copy_from_slice(&omissions.to_le_bytes());
        bytes[16] = self.address_bytes as u8;
        bytes
    }

    fn read_address(self, encoded: &[u8]) -> u64 {
        let mut value = [0; 8];
        value[..self.address_bytes].copy_from_slice(encoded);
        u64::from_le_bytes(value)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Historical,
    Current,
    Retired,
}

#[derive(Clone, Copy)]
pub(crate) struct Row {
    pub(crate) key: [u8; 32],
    pub(crate) sequence: u64,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) len: u64,
    pub(crate) checksum: u64,
    pub(crate) kind: Kind,
}

pub(crate) struct Inventory<'a> {
    pub(crate) next: u64,
    pub(crate) omissions: &'a [u8],
    entries: &'a [u8],
    layout: Layout,
}

impl<'a> Inventory<'a> {
    pub(crate) fn decode(payload: &'a [u8]) -> Result<Self, &'static str> {
        let (header, entries) = payload
            .split_at_checked(HEADER)
            .ok_or("truncated raw checkpoint header")?;
        let next = number(&header[..8]);
        let address_bytes = usize::from(header[16]);
        if !(1..=8).contains(&address_bytes) {
            return Err("invalid raw checkpoint address width");
        }
        let layout = Layout { address_bytes };
        let omission_bytes = usize::try_from(number(&header[8..16]))
            .ok()
            .and_then(|count| count.checked_mul(OMISSION_ENTRY))
            .ok_or("raw checkpoint omission count overflows")?;
        let (omissions, entries) = entries
            .split_at_checked(omission_bytes)
            .ok_or("truncated raw checkpoint omissions")?;
        if entries.len() % layout.row_bytes() != 0 || next == 0 {
            return Err("invalid raw checkpoint size or sequence");
        }
        Ok(Self {
            next,
            omissions,
            entries,
            layout,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len() / self.layout.row_bytes()
    }

    #[inline(never)]
    pub(crate) fn delta_rows(
        &self, limit: u64, metadata: Range<u64>, window: Range<u64>,
        root: [u8; 32], receipt: [u8; 32], overhead: u64,
        receipt_key_for: impl Fn([u8; 32]) -> [u8; 32],
    ) -> Result<(u64, [Option<Row>; super::raw_span_wire::MAX_DELTA_ROWS]), &'static str> {
        let count = self.len();
        if !self.omissions.is_empty() || count == 0 || count % 2 != 0
            || count > super::raw_span_wire::MAX_DELTA_ROWS
            || self.layout.address_bytes != Layout::for_member(limit).address_bytes
        {
            return Err("invalid detached inventory rows");
        }
        let names = DetachedNames::new(root, receipt);
        let mut rows = [None; super::raw_span_wire::MAX_DELTA_ROWS];
        for (i, row) in self.rows(limit, metadata.clone(), window.clone(), receipt, overhead).enumerate() {
            let row = row?;
            if row.kind != Kind::Current || !names.allows(row.key)
                || row.start % super::raw_receipt_wire::ALIGN != 0
                || row.end - row.start > MAX_DETACHED_FRAME_BYTES
            {
                return Err("detached inventory row is not a new immutable frame");
            }
            rows[i] = Some(row);
        }
        // The inventory is keyed by name, but one physical grant is a
        // sequence of pairs in birth and media order. Check that shape
        // before any consumer follows a row address.
        for i in 1..count {
            let mut j = i;
            while j > 0 && rows[j - 1].unwrap().sequence > rows[j].unwrap().sequence {
                rows.swap(j - 1, j);
                j -= 1;
            }
        }
        let align = super::raw_receipt_wire::ALIGN;
        let first = rows[0].unwrap();
        let mut end = first.start;
        for (i, row) in rows[..count].iter().enumerate() {
            let row = row.unwrap();
            if first.sequence.checked_add(i as u64) != Some(row.sequence)
                || end.checked_next_multiple_of(align) != Some(row.start)
                || (i % 2 == 1 && receipt_key_for(rows[i - 1].unwrap().key) != row.key)
            {
                return Err("detached inventory does not contain its exact positioned pairs");
            }
            end = row.end;
        }
        if end - first.start > MAX_DETACHED_FRAME_BYTES
            || end.checked_next_multiple_of(align) != Some(metadata.start)
            || (first.start < window.end && window.start < metadata.end)
        {
            return Err("detached inventory exceeds its physical grant");
        }
        Ok((metadata.end - first.start, rows))
    }

    #[allow(dead_code)] // The native consumer does not need the encoded row.
    pub(crate) fn rows(
        &self,
        limit: u64,
        metadata: Range<u64>,
        window: Range<u64>,
        receipt: [u8; 32],
        overhead: u64,
    ) -> impl Iterator<Item = Result<Row, &'static str>> + '_ {
        self.encoded_rows(limit, metadata, window, receipt, overhead)
            .map(|entry| entry.map(|(row, _)| row))
    }

    /// Return the checked row and its exact bytes, without re-encoding it.
    pub(crate) fn encoded_rows(
        &self,
        limit: u64,
        metadata: Range<u64>,
        window: Range<u64>,
        receipt: [u8; 32],
        overhead: u64,
    ) -> impl Iterator<Item = Result<(Row, &'a [u8]), &'static str>> + '_ {
        let mut previous: Option<([u8; 32], u64, Kind)> = None;
        let entries = self.entries;
        entries.chunks_exact(self.layout.row_bytes())
            .map(move |encoded| {
                let entry = encoded;
                let (key, entry) = entry.split_at(32);
                let key = key.try_into().unwrap();
                let (offset, entry) = entry.split_at(self.layout.address_bytes);
                let (len, entry) = entry.split_at(self.layout.address_bytes);
                let (sequence, entry) = entry.split_at(8);
                let (checksum, kind) = entry.split_at(8);
                let start = self.layout.read_address(offset);
                let len = self.layout.read_address(len);
                let sequence = number(sequence);
                let end = start
                    .checked_add(len.saturating_add(overhead))
                    .ok_or("raw checkpoint record address overflows")?;
                let kind = match kind[0] {
                    0 => Kind::Historical,
                    1 => Kind::Current,
                    2 => Kind::Retired,
                    _ => return Err("invalid raw checkpoint record"),
                };
                if start < DATA_START
                    || end > limit
                    || [&metadata, &window]
                        .into_iter()
                        .any(|r| start < r.end && r.start < end)
                    || sequence == 0
                    || sequence >= self.next
                    || previous.is_some_and(|(k, s, flag)| {
                        (k, s) >= (key, sequence) || (k == key && flag == Kind::Current)
                    })
                    || (key == receipt && kind == Kind::Current)
                {
                    return Err("invalid raw checkpoint record");
                }
                previous = Some((key, sequence, kind));
                let row = Row {
                    key,
                    sequence,
                    start,
                    end,
                    len,
                    checksum: number(checksum),
                    kind,
                };
                Ok((row, encoded))
            })
    }
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}
