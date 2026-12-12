// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

//! Private raw reader for the selected plain-unit carrier trial.
use std::ops::Range;

#[cfg(test)]
use crate::ObjectKey;

use super::{
    INTEGRITY_TRAILER_V2_LEN, LocalObjectStore, ObjectLocation, RECORD_FOOTER_LEN,
    RECORD_FORMAT_VERSION, RECORD_HEADER_LEN, RawPositionedIo, RawReadLease, Result, StoreError,
    decode_footer, decode_header, decode_integrity_trailer_v2, io_error, record_wire,
    validate_location_header,
};

pub(crate) const UNIT: usize = 128 * 1024;
pub(crate) const MAX_UNITS: usize = 8;
const ENVELOPE_LEN: usize = RECORD_HEADER_LEN + RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN;

const CONTENT_V6_PREFIX: usize = 44;

/// The selected layout, never inferred from unverified record bytes.
#[derive(Clone, Copy)]
pub(crate) enum PlainUnitLayout {
    #[cfg(test)]
    Raw,
    ContentV6,
}

impl PlainUnitLayout {
    pub(crate) const fn prefix_len(self) -> usize {
        match self {
            #[cfg(test)]
            Self::Raw => 0,
            Self::ContentV6 => CONTENT_V6_PREFIX,
        }
    }

    pub(crate) fn logical_len(self, stored_len: u64) -> Option<usize> {
        let len = usize::try_from(stored_len)
            .ok()?
            .checked_sub(self.prefix_len())?;
        (1..=MAX_UNITS * UNIT).contains(&len).then_some(len)
    }
}

/// Supplied by an authenticated selected mapping, not by inspecting the read candidate.
pub(crate) struct PlainUnitWitness<'a> {
    pub(crate) layout: PlainUnitLayout,
    pub(crate) location: ObjectLocation,
    pub(crate) envelope: Option<blake3::Hash>,
    pub(crate) units: &'a [blake3::Hash],
}

/// Witness for the exact submitted bytes as verified after dependency sealing.
/// The publisher must still bind the Pool receipt and select the parent.
#[cfg(test)]
pub(crate) struct SealedPlainUnits {
    pub(crate) layout: PlainUnitLayout,
    pub(crate) location: ObjectLocation,
    pub(crate) envelope: blake3::Hash,
    pub(crate) units: Vec<blake3::Hash>,
}

#[cfg(test)]
impl LocalObjectStore {
    /// Call only after strict batch verification of this exact payload and
    /// receipt. Missing readback is not permission to read the member again.
    pub(crate) fn plain_units_from_verified_batch(
        &self,
        key: ObjectKey,
        layout: PlainUnitLayout,
    ) -> Result<Option<SealedPlainUnits>> {
        let Some(location) = self.location_of(key) else {
            return Ok(None);
        };
        let Some(record) = self.prepublication_readback_record(location) else {
            return Ok(None);
        };
        if record.compression_algorithm != 0 || layout.logical_len(location.payload_len).is_none() {
            return Ok(None);
        }
        let invalid = || StoreError::CorruptHeader {
            segment_id: location.segment_id,
            offset: location.record_offset,
            reason: "plain unit readback is outside its verified frame",
        };
        let bytes = &self.prepublication_readback_bytes;
        let header_start = record
            .payload_start
            .checked_sub(RECORD_HEADER_LEN)
            .ok_or_else(invalid)?;
        let header = bytes
            .get(header_start..record.payload_start)
            .ok_or_else(invalid)?;
        let decoded = decode_header(
            header.try_into().map_err(|_| invalid())?,
            location.segment_id,
            location.record_offset,
        )?;
        if decoded.format_version != RECORD_FORMAT_VERSION {
            return Ok(None);
        }
        let payload = bytes
            .get(record.payload_start..record.payload_end)
            .ok_or_else(invalid)?;
        let end = record
            .payload_end
            .checked_add(RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN)
            .ok_or_else(invalid)?;
        let tail = bytes.get(record.payload_end..end).ok_or_else(invalid)?;
        Ok(Some(SealedPlainUnits::from_verified_frame(
            layout, location, header, payload, tail,
        )))
    }
}

#[cfg(test)]
impl SealedPlainUnits {
    fn from_verified_frame(
        layout: PlainUnitLayout,
        location: ObjectLocation,
        header: &[u8],
        payload: &[u8],
        tail: &[u8],
    ) -> Self {
        let mut envelope = blake3::Hasher::new();
        let (prefix, logical) = payload.split_at(layout.prefix_len());
        envelope.update(header);
        envelope.update(prefix);
        envelope.update(tail);
        Self {
            layout,
            location,
            envelope: envelope.finalize(),
            units: logical.chunks(UNIT).map(blake3::hash).collect(),
        }
    }
}

#[cfg(test)]
impl RawReadLease {
    pub(crate) fn observe_sealed_plain_units(
        &self,
        record: &super::LeasedRawRecord,
        layout: PlainUnitLayout,
        submitted: &[u8],
    ) -> Result<SealedPlainUnits> {
        assert!(self.held, "raw member read requires a held generation");
        let at = record.location;
        let invalid = || StoreError::CorruptHeader {
            segment_id: at.segment_id,
            offset: at.record_offset,
            reason: "sealed plain unit record disagrees with submitted bytes",
        };
        if layout.logical_len(at.payload_len).is_none() || at.payload_len != submitted.len() as u64
        {
            return Err(invalid());
        }
        LocalObjectStore::validate_indexed_payload_offset(at)?;
        let frame = LocalObjectStore::read_raw_record_tail_with_read(
            &self.current_file,
            &self.path,
            self.data_end,
            at,
            RawPositionedIo::SingleAttempt,
        )?;
        if frame.header.format_version != RECORD_FORMAT_VERSION
            || frame.header.compression_algorithm != 0
        {
            return Err(invalid());
        }
        let (payload, _) = frame.verify(&self.path, at)?;
        if payload != submitted {
            return Err(invalid());
        }
        // Hash framing from the same observation that verified the full payload.
        Ok(SealedPlainUnits::from_verified_frame(
            layout,
            at,
            &frame.header_bytes,
            payload,
            &frame.bytes[payload.len()..],
        ))
    }
}

/// Verified bytes for this request only. The caller still owes live-view
/// authorization and physical custody through reply delivery.
#[must_use]
pub(crate) struct VerifiedUnits {
    prefix: [u8; CONTENT_V6_PREFIX],
    prefix_len: usize,
    buffer: Vec<u8>,
    reply: Range<usize>,
}

impl VerifiedUnits {
    /// A filesystem caller must still check the decoded identity and codec.
    pub(crate) fn authenticated_prefix(&self) -> &[u8] {
        &self.prefix[..self.prefix_len]
    }
}

impl AsRef<[u8]> for VerifiedUnits {
    fn as_ref(&self) -> &[u8] {
        &self.buffer[self.reply.clone()]
    }
}

impl RawReadLease {
    /// Read one run of complete units, including a possibly short last unit.
    /// Do not use this as a whole-record scrub verdict.
    pub(crate) fn read_authenticated_plain_units(
        &self,
        witness: &PlainUnitWitness<'_>,
        request: Range<usize>,
    ) -> Result<VerifiedUnits> {
        assert!(self.held, "raw member read requires a held generation");
        let at = witness.location;
        let corrupt = |reason| StoreError::CorruptHeader {
            segment_id: at.segment_id,
            offset: at.record_offset,
            reason,
        };
        let prefix_len = witness.layout.prefix_len();
        let len = witness
            .layout
            .logical_len(at.payload_len)
            .ok_or_else(|| corrupt("invalid selected plain unit length"))?;
        if witness.units.len() != len.div_ceil(UNIT)
            || request.start >= request.end
            || request.end > len
        {
            return Err(corrupt("invalid selected plain unit geometry"));
        }
        LocalObjectStore::validate_indexed_payload_offset(at)?;
        let range = record_wire::checked_record_range(
            RECORD_FORMAT_VERSION,
            at.payload_len,
            at.record_offset,
        )
        .ok_or_else(|| corrupt("selected plain record range overflows"))?;
        if range.end_offset > self.data_end {
            return Err(corrupt(
                "selected plain record extends beyond the admitted member",
            ));
        }

        let mut envelope = [0; ENVELOPE_LEN + CONTENT_V6_PREFIX];
        let envelope = &mut envelope[..ENVELOPE_LEN + prefix_len];
        let (header, tail) = envelope.split_at_mut(RECORD_HEADER_LEN + prefix_len);
        let read = |bytes: &mut [u8], offset| {
            RawPositionedIo::SingleAttempt
                .read_at(&self.current_file, bytes, offset)
                .map_err(|error| io_error("read authenticated plain units", &self.path, error))
        };
        read(header, at.record_offset)?;
        read(tail, range.footer_offset)?;
        if witness.envelope.is_some_and(|expected| blake3::hash(envelope) != expected) {
            return Err(corrupt(
                "plain record envelope differs from selected mapping",
            ));
        }
        let header = decode_header(
            envelope[..RECORD_HEADER_LEN].try_into().unwrap(),
            at.segment_id,
            at.record_offset,
        )?;
        validate_location_header(at, header)?;
        if header.format_version != RECORD_FORMAT_VERSION || header.compression_algorithm != 0 {
            return Err(corrupt(
                "selected plain unit record is not a plain production frame",
            ));
        }
        let footer_start = RECORD_HEADER_LEN + prefix_len;
        let footer_end = footer_start + RECORD_FOOTER_LEN;
        decode_footer(
            envelope[footer_start..footer_end].try_into().unwrap(),
            header,
            at.segment_id,
            range.footer_offset,
        )?;
        let trailer = decode_integrity_trailer_v2(envelope[footer_end..].try_into().unwrap())?;
        record_wire::verify_trailer_header(
            trailer.format_version,
            trailer.digest_suite,
            header.format_version,
        )
        .map_err(corrupt)?;

        let first = request.start / UNIT;
        let stop = request.end.div_ceil(UNIT);
        let start = first * UNIT;
        let end = (stop * UNIT).min(len);
        let mut buffer = vec![0; end - start];
        read(
            &mut buffer,
            range.payload_offset + (prefix_len + start) as u64,
        )?;
        for (bytes, expected) in buffer.chunks(UNIT).zip(&witness.units[first..stop]) {
            if blake3::hash(bytes) != *expected {
                return Err(corrupt("plain unit differs from selected mapping"));
            }
        }
        let mut prefix = [0; CONTENT_V6_PREFIX];
        prefix[..prefix_len].copy_from_slice(&envelope[RECORD_HEADER_LEN..footer_start]);
        Ok(VerifiedUnits {
            prefix,
            prefix_len,
            buffer,
            reply: request.start - start..request.end - start,
        })
    }
}
