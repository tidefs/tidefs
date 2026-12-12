// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Allocation-free decoding of the raw Store's selected inventory.
//! Callers verify the descriptor's payload digest first and check global
//! uniqueness of births and disjointness of ranges before using any row.

use super::raw_receipt_wire::DATA_START;
use core::ops::Range;

pub(crate) const HEADER: usize = 17;
pub(crate) const OMISSION_ENTRY: usize = 64;
#[cfg(feature = "root-bound-allocation-trial")]
pub(crate) const GROUP_ADDRESS_FLAG: u8 = 0x80;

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
        Self::decode_inner(payload)
    }

    #[cfg(feature = "root-bound-allocation-trial")]
    pub(crate) fn decode_with_group(payload: &'a [u8]) -> Result<(Self, Option<Range<u64>>), &'static str> {
        if payload.get(16).is_some_and(|width| width & GROUP_ADDRESS_FLAG != 0) {
            let group = payload.get(HEADER..HEADER + 16).ok_or("short raw allocation group")?;
            return Ok((Self::decode_parts(&payload[..HEADER], &payload[HEADER + 16..], payload[16] & !GROUP_ADDRESS_FLAG)?,
                Some(number(&group[..8])..number(&group[8..]))));
        }
        Ok((Self::decode(payload)?, None))
    }

    fn decode_inner(payload: &'a [u8]) -> Result<Self, &'static str> {
        let (header, entries) = payload
            .split_at_checked(HEADER)
            .ok_or("truncated raw checkpoint header")?;
        Self::decode_parts(header, entries, header[16])
    }

    fn decode_parts(header: &[u8], entries: &'a [u8], width: u8) -> Result<Self, &'static str> {
        let next = number(&header[..8]);
        let address_bytes = usize::from(width);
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

    pub(crate) fn rows(
        &self,
        limit: u64,
        metadata: Range<u64>,
        window: Range<u64>,
        receipt: [u8; 32],
        overhead: u64,
    ) -> impl Iterator<Item = Result<Row, &'static str>> + '_ {
        let mut previous: Option<([u8; 32], u64, Kind)> = None;
        self.entries
            .chunks_exact(self.layout.row_bytes())
            .map(move |entry| {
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
                Ok(Row {
                    key,
                    sequence,
                    start,
                    end,
                    len,
                    checksum: number(checksum),
                    kind,
                })
            })
    }
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}
