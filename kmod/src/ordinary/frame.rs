// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Encode and verify one ordinary Store append frame, for both kernel carriers.
use super::{
    dirty,
    receipt::{production_payload_digest, production_record_digest, read_plain},
    record_wire::{self as wire, CheckedRecordRange, Header, RecordKind, Trailer},
    Member,
};
use kernel::{error::code, prelude::*};

pub(crate) struct Frame<'a> {
    pub(crate) at: u64,
    pub(crate) header: Header,
    pub(crate) range: CheckedRecordRange,
    pub(crate) payload: &'a [u8],
}

impl<'a> Frame<'a> {
    pub(crate) fn put(
        at: u64,
        sequence: u64,
        epoch: u64,
        key: [u8; 32],
        parent: Option<u64>,
        payload: &'a [u8],
    ) -> Result<Self> {
        let header = Header {
            format_version: wire::RECORD_FORMAT_VERSION,
            raw_window_epoch: epoch,
            raw_receipt_parent: parent,
            raw_receipt_prepared: parent.is_some(),
            kind: RecordKind::Put,
            sequence,
            key,
            payload_len: payload.len() as u64,
            payload_checksum: wire::checksum64(payload),
            compression_algorithm: 0,
        };
        let range = wire::checked_record_range(header.format_version, header.payload_len, at)
            .ok_or(code::ENOSPC)?;
        Ok(Self {
            at,
            header,
            range,
            payload,
        })
    }

    pub(crate) fn delete(
        at: u64,
        sequence: u64,
        epoch: u64,
        key: [u8; 32],
    ) -> Result<Frame<'static>> {
        let payload = &[];
        let header = Header {
            format_version: wire::RECORD_FORMAT_VERSION,
            raw_window_epoch: epoch,
            raw_receipt_parent: None,
            raw_receipt_prepared: false,
            kind: RecordKind::Delete,
            sequence,
            key,
            payload_len: 0,
            payload_checksum: wire::checksum64(payload),
            compression_algorithm: 0,
        };
        let range = wire::checked_record_range(header.format_version, 0, at).ok_or(code::ENOSPC)?;
        Ok(Frame {
            at,
            header,
            range,
            payload,
        })
    }

    #[inline(never)]
    pub(crate) fn copy(&self, out: &mut [u8]) -> Result<()> {
        let mut header = [0; wire::RECORD_HEADER_LEN];
        wire::encode_header(&mut header, self.header);
        let footer = wire::encode_footer(self.header);
        let body = production_payload_digest(self.header, self.payload);
        let full = production_record_digest(self.header, body, &header, self.payload, &footer);
        let trailer = wire::encode_trailer(&Trailer {
            format_version: self.header.format_version,
            digest_suite: wire::INTEGRITY_TRAILER_V2_DIGEST_SUITE_ID,
            payload_digest: body,
            record_digest: full,
            shard_count: 0,
            shard_index: 0,
            ec_k: 0,
            ec_m: 0,
        });
        if self.range.end_offset - self.at != out.len() as u64 {
            return Err(code::EINVAL);
        }
        let (h, tail) = out.split_at_mut(header.len());
        let (p, tail) = tail.split_at_mut(self.payload.len());
        let (f, t) = tail.split_at_mut(footer.len());
        h.copy_from_slice(&header);
        p.copy_from_slice(self.payload);
        f.copy_from_slice(&footer);
        t.copy_from_slice(&trailer);
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn verify(&self, member: &Member, canonical_receipt_key: [u8; 32]) -> Result<()> {
        let mut actual = [0; wire::RECORD_HEADER_LEN];
        let mut expected = [0; wire::RECORD_HEADER_LEN];
        wire::encode_header(&mut expected, self.header);
        member.read_exact(self.at, &mut actual)?;
        if actual != expected {
            return Err(dirty());
        }
        let header =
            wire::decode_header(&actual, || Some(canonical_receipt_key)).map_err(|_| dirty())?;
        let observed = read_plain(member, header, self.range, self.payload.len())?;
        if observed.as_slice() != self.payload {
            return Err(dirty());
        }
        Ok(())
    }
}
