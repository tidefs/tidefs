// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Domain-separated record framing and exact PUT identity. Allocation and
//! bounds on I/O are the caller's responsibility. The verified record is not
//! itself authorization to select it in an index or a placement receipt.

use super::blake3;
pub const RECORD_HEADER_LEN: usize = 96;
pub const RECORD_HEADER_LEN_U64: u64 = RECORD_HEADER_LEN as u64;
pub const RECORD_FOOTER_LEN: usize = 16;
pub const RECORD_FOOTER_LEN_U64: u64 = RECORD_FOOTER_LEN as u64;
pub const RECORD_FORMAT_VERSION_V1_NO_FOOTER: u16 = 1;
pub const RECORD_FORMAT_VERSION_V2_FOOTER: u16 = 2;
pub const RECORD_FORMAT_VERSION: u16 = 3;
pub const RECORD_MAGIC_ASCII: &str = "VLOSREC1";
pub const RECORD_FOOTER_MAGIC_ASCII: &str = "VLOSEND2";
pub const RECORD_MAGIC_BYTES: [u8; 8] = *b"VLOSREC1";
pub const RECORD_FOOTER_MAGIC_BYTES: [u8; 8] = *b"VLOSEND2";
pub(crate) const RECORD_MAGIC: [u8; 8] = RECORD_MAGIC_BYTES;
pub(crate) const RECORD_FOOTER_MAGIC: [u8; 8] = RECORD_FOOTER_MAGIC_BYTES;
pub(crate) const HEADER_CHECKSUM_SEED: u64 = 0x5649_4245_4653_4831;
pub(crate) const FOOTER_CHECKSUM_SEED: u64 = 0x5649_4245_4653_4632;
pub(crate) const KEY_DERIVE_SEED: u64 = 0x5649_4245_4653_4b31;
pub(crate) const COMMIT_MARKER_BASE: u64 = 0xc0a1_f00d_d15c_a11d;
pub(crate) const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
pub(crate) const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
pub const INTEGRITY_TRAILER_V2_LEN: usize = 112;
pub const INTEGRITY_TRAILER_V2_LEN_U64: u64 = INTEGRITY_TRAILER_V2_LEN as u64;
pub const INTEGRITY_TRAILER_V2_MAGIC_ASCII: &str = "VLOSINT4";
pub const INTEGRITY_TRAILER_V2_MAGIC_BYTES: [u8; 8] = *b"VLOSINT4";
pub const INTEGRITY_TRAILER_V2_DIGEST_SUITE_ID: u16 = 1; // BLAKE3-256
pub(crate) const DOMAIN_CONTEXT_PUT_RECORD: &str = "tidefs.put_record.v1";
pub(crate) const DOMAIN_CONTEXT_DELETE_RECORD: &str = "tidefs.delete_record.v1";
pub const RECORD_OVERHEAD_BYTES: u64 =
    RECORD_HEADER_LEN_U64 + RECORD_FOOTER_LEN_U64 + INTEGRITY_TRAILER_V2_LEN_U64;

#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordKind {
    Put = 1,
    Delete = 2,
    Retire = 3,
}

/// Decode error for `RecordKind::try_from(u16)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordKindDecodeError {
    UnknownRecordKind(u16),
}

impl RecordKind {
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    #[must_use]
    pub const fn human_name(self) -> &'static str {
        match self {
            Self::Put => "put object bytes",
            Self::Delete => "delete object tombstone",
            Self::Retire => "retire exact raw Pool payload",
        }
    }
}

impl TryFrom<u16> for RecordKind {
    type Error = RecordKindDecodeError;

    fn try_from(value: u16) -> core::result::Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Put),
            2 => Ok(Self::Delete),
            3 => Ok(Self::Retire),
            _ => Err(RecordKindDecodeError::UnknownRecordKind(value)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Header {
    pub(crate) format_version: u16,
    pub(crate) raw_window_epoch: u64,
    // Raw canonical receipts link to the previous independently selected birth.
    pub(crate) raw_receipt_parent: Option<u64>,
    pub(crate) raw_receipt_prepared: bool,
    pub(crate) kind: RecordKind,
    pub(crate) sequence: u64,
    pub(crate) key: [u8; 32],
    pub(crate) payload_len: u64,
    pub(crate) payload_checksum: u64,
    /// Compression algorithm applied to the payload (0 = uncompressed).
    pub(crate) compression_algorithm: u8,
}

impl Header {
    pub(crate) fn matches_put(
        &self,
        key: [u8; 32],
        sequence: u64,
        len: u64,
        checksum: u64,
    ) -> bool {
        self.kind == RecordKind::Put
            && self.key == key
            && self.sequence == sequence
            && self.payload_len == len
            && self.payload_checksum == checksum
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HeaderError {
    Corrupt(&'static str),
    Version(u16),
    Kind(u16),
}

pub(crate) fn encode_header(dst: &mut [u8; RECORD_HEADER_LEN], record: Header) {
    dst[0..8].copy_from_slice(&RECORD_MAGIC);
    write_u16(&mut dst[8..10], record.format_version);
    write_u16(&mut dst[10..12], record.kind.as_u16());
    write_u16(
        &mut dst[12..14],
        u16::try_from(RECORD_HEADER_LEN).expect("RECORD_HEADER_LEN fits in u16"),
    );
    dst[14] = record.compression_algorithm;
    dst[15] = u8::from(record.raw_receipt_parent.is_some()) + u8::from(record.raw_receipt_prepared);
    write_u64(&mut dst[16..24], record.sequence);
    write_u64(&mut dst[24..32], record.payload_len);
    write_u64(&mut dst[32..40], record.payload_checksum);
    write_u64(&mut dst[40..48], 0);
    write_u64(
        &mut dst[48..56],
        // The raw receipt is already framed by its header checksum, footer,
        // and production-integrity trailer. Use this word for its parent.
        record.raw_receipt_parent.unwrap_or_else(|| {
            commit_marker(
                record.kind,
                record.sequence,
                record.payload_len,
                record.payload_checksum,
                record.key,
            )
        }),
    );
    dst[56..88].copy_from_slice(&record.key);
    write_u64(&mut dst[88..96], record.raw_window_epoch);
    let header_checksum = checksum_header(dst);
    write_u64(&mut dst[40..48], header_checksum);
}

pub(crate) fn decode_header(
    src: &[u8; RECORD_HEADER_LEN],
    raw_receipt_key: impl FnOnce() -> Option<[u8; 32]>,
) -> Result<Header, HeaderError> {
    if src[0..8] != RECORD_MAGIC[..] {
        return Err(HeaderError::Corrupt(
            "record magic does not match local object-store format",
        ));
    }
    let version = read_u16(&src[8..10]);
    if version != RECORD_FORMAT_VERSION_V1_NO_FOOTER
        && version != RECORD_FORMAT_VERSION_V2_FOOTER
        && version != RECORD_FORMAT_VERSION
    {
        return Err(HeaderError::Version(version));
    }
    let raw_kind = read_u16(&src[10..12]);
    let kind = RecordKind::try_from(raw_kind).map_err(|_| HeaderError::Kind(raw_kind))?;
    let header_len = read_u16(&src[12..14]);
    if usize::from(header_len) != RECORD_HEADER_LEN {
        return Err(HeaderError::Corrupt(
            "record header length is not supported",
        ));
    }
    let compression_algorithm = src[14];
    let raw_window_epoch = read_u64(&src[88..96]);
    if src[15] > 2 || (version != RECORD_FORMAT_VERSION && (src[15] != 0 || raw_window_epoch != 0))
    {
        return Err(HeaderError::Corrupt("reserved header bytes are not zero"));
    }
    let sequence = read_u64(&src[16..24]);
    let payload_len = read_u64(&src[24..32]);
    let payload_checksum = read_u64(&src[32..40]);
    let declared_header_checksum = read_u64(&src[40..48]);
    let mut key = [0_u8; 32];
    key.copy_from_slice(&src[56..88]);
    let word = read_u64(&src[48..56]);
    let raw_receipt_parent = (src[15] != 0).then_some(word);
    let raw_receipt_prepared = src[15] == 2;
    let valid_marker = if let Some(parent) = raw_receipt_parent {
        kind == RecordKind::Put
            && compression_algorithm == 0
            && raw_receipt_key() == Some(key)
            && parent < sequence
    } else {
        word == commit_marker(kind, sequence, payload_len, payload_checksum, key)
    };
    if !valid_marker {
        return Err(HeaderError::Corrupt(
            "commit marker does not match the record fields",
        ));
    }
    let actual_header_checksum = checksum_header(src);
    if declared_header_checksum != actual_header_checksum {
        return Err(HeaderError::Corrupt(
            "header checksum does not match the record fields",
        ));
    }
    Ok(Header {
        format_version: version,
        raw_window_epoch,
        raw_receipt_parent,
        raw_receipt_prepared,
        kind,
        sequence,
        key,
        payload_len,
        payload_checksum,
        compression_algorithm,
    })
}

pub(crate) const fn record_overhead_for_format(format_version: u16) -> u64 {
    RECORD_HEADER_LEN_U64
        .saturating_add(if record_has_footer(format_version) {
            RECORD_FOOTER_LEN_U64
        } else {
            0
        })
        .saturating_add(if record_has_production_integrity_trailer(format_version) {
            INTEGRITY_TRAILER_V2_LEN_U64
        } else {
            0
        })
}

pub(crate) const fn record_has_footer(format_version: u16) -> bool {
    format_version >= RECORD_FORMAT_VERSION_V2_FOOTER
}

pub(crate) const fn record_has_production_integrity_trailer(format_version: u16) -> bool {
    format_version >= RECORD_FORMAT_VERSION
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckedRecordRange {
    pub(crate) payload_offset: u64,
    pub(crate) payload_end_offset: u64,
    pub(crate) footer_offset: u64,
    pub(crate) integrity_trailer_offset: Option<u64>,
    pub(crate) end_offset: u64,
}

pub(crate) fn checked_record_range(format: u16, len: u64, at: u64) -> Option<CheckedRecordRange> {
    let payload_offset = at.checked_add(RECORD_HEADER_LEN_U64)?;
    let payload_end_offset = payload_offset.checked_add(len)?;
    let footer_offset = payload_end_offset;
    let mut end_offset = payload_end_offset;
    if record_has_footer(format) {
        end_offset = end_offset.checked_add(RECORD_FOOTER_LEN_U64)?;
    }
    let integrity_trailer_offset = if record_has_production_integrity_trailer(format) {
        let at = end_offset;
        end_offset = end_offset.checked_add(INTEGRITY_TRAILER_V2_LEN_U64)?;
        Some(at)
    } else {
        None
    };
    Some(CheckedRecordRange {
        payload_offset,
        payload_end_offset,
        footer_offset,
        integrity_trailer_offset,
        end_offset,
    })
}

pub(crate) fn encode_footer(record: Header) -> [u8; RECORD_FOOTER_LEN] {
    let mut out = [0_u8; RECORD_FOOTER_LEN];
    out[0..8].copy_from_slice(&RECORD_FOOTER_MAGIC);
    write_u64(&mut out[8..16], footer_marker(record));
    out
}

pub(crate) fn decode_footer(
    src: &[u8; RECORD_FOOTER_LEN],
    record: Header,
) -> Result<(), &'static str> {
    if src[0..8] != RECORD_FOOTER_MAGIC[..] {
        return Err("record footer magic does not match local object-store format");
    }
    let declared = read_u64(&src[8..16]);
    let expected = footer_marker(record);
    if declared != expected {
        return Err("record footer commit marker does not match the record fields");
    }
    Ok(())
}

fn checksum_header(src: &[u8; RECORD_HEADER_LEN]) -> u64 {
    let mut tmp = *src;
    write_u64(&mut tmp[40..48], 0);
    checksum64_with_seed(&tmp, HEADER_CHECKSUM_SEED)
}

/// Compact payload checksum shared by raw records and filesystem references.
/// The 64-bit value does not replace production record or receipt digests.
#[must_use]
pub(crate) fn checksum64(bytes: &[u8]) -> u64 {
    read_u64(&blake3::derive_key(PAYLOAD_CHECKSUM_CONTEXT, bytes)[..8])
}
pub(crate) const PAYLOAD_CHECKSUM_CONTEXT: &str = "TideFS payload checksum";
fn checksum64_with_seed_and_len(bytes: &[u8], seed: u64) -> u64 {
    let mut framed = [0_u8; 8];
    framed.copy_from_slice(&(bytes.len() as u64).to_le_bytes());
    let hash = checksum64_with_seed(&framed, seed);
    checksum64_continue(bytes, hash)
}

pub(crate) fn checksum64_with_seed(bytes: &[u8], seed: u64) -> u64 {
    checksum64_continue(bytes, FNV_OFFSET_BASIS ^ seed)
}

fn checksum64_continue(bytes: &[u8], mut state: u64) -> u64 {
    for byte in bytes {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(FNV_PRIME);
        state ^= state.rotate_left(23);
    }
    state
}

fn footer_marker(record: Header) -> u64 {
    checksum64_with_seed(&record.key, FOOTER_CHECKSUM_SEED)
        ^ u64::from(record.format_version).rotate_left(5)
        ^ u64::from(record.kind.as_u16()).rotate_left(13)
        ^ record.raw_window_epoch.rotate_left(7)
        ^ record.sequence.rotate_left(17)
        ^ record.payload_len.rotate_left(31)
        ^ record.payload_checksum.rotate_left(47)
        ^ record
            .raw_receipt_parent
            .map_or(0, |parent| !parent)
            .rotate_left(59)
        ^ if record.raw_receipt_prepared {
            0x8061_3d14_899a_5db2
        } else {
            0
        }
}

fn commit_marker(
    kind: RecordKind,
    sequence: u64,
    payload_len: u64,
    payload_checksum: u64,
    key: [u8; 32],
) -> u64 {
    COMMIT_MARKER_BASE
        ^ u64::from(kind.as_u16()).rotate_left(3)
        ^ sequence.rotate_left(11)
        ^ payload_len.rotate_left(29)
        ^ payload_checksum.rotate_left(41)
        ^ checksum64_with_seed(&key, KEY_DERIVE_SEED).rotate_left(7)
}

pub(crate) fn name_key(name: &[u8]) -> [u8; 32] {
    let mut out = [0_u8; 32];
    for lane in 0..4 {
        let seed = KEY_DERIVE_SEED ^ (lane as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let digest = checksum64_with_seed_and_len(name, seed);
        out[lane * 8..(lane + 1) * 8].copy_from_slice(&digest.to_le_bytes());
    }
    out
}

fn read_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes.try_into().unwrap())
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

fn write_u16(out: &mut [u8], value: u16) {
    out.copy_from_slice(&value.to_le_bytes());
}

fn write_u64(out: &mut [u8], value: u64) {
    out.copy_from_slice(&value.to_le_bytes());
}

/// Seed the exact shared production-integrity prefix.
fn integrity_prefix(record: Header) -> [u8; 60] {
    let mut prefix = [0; 60];
    prefix[..2].copy_from_slice(&record.format_version.to_le_bytes());
    prefix[2..4].copy_from_slice(&record.kind.as_u16().to_le_bytes());
    prefix[4..12].copy_from_slice(&record.sequence.to_le_bytes());
    prefix[12..20].copy_from_slice(&record.payload_len.to_le_bytes());
    prefix[20..28].copy_from_slice(&record.payload_checksum.to_le_bytes());
    prefix[28..].copy_from_slice(&record.key);
    prefix
}

/// Compute both full digests. `record_hasher` starts at the per-kind domain;
/// `hash_seeded` hashes a fork of the prefix without advancing it.
pub(crate) fn integrity_digests(
    record_hasher: &mut blake3::Hasher,
    hash_seeded: impl FnOnce(&blake3::Hasher, &[u8]) -> [u8; 32],
    record: Header,
    header: &[u8; RECORD_HEADER_LEN],
    payload: &[u8],
    footer: &[u8; RECORD_FOOTER_LEN],
) -> ([u8; 32], [u8; 32]) {
    record_hasher.update(&integrity_prefix(record));
    let payload_digest = hash_seeded(record_hasher, payload);
    // Group the small fields without moving or copying the payload. The
    // two digests still consume their original, different byte sequences.
    let mut head = [0; 40 + RECORD_HEADER_LEN];
    head[..32].copy_from_slice(&payload_digest);
    head[32..40].copy_from_slice(&(RECORD_HEADER_LEN as u64).to_le_bytes());
    head[40..].copy_from_slice(header);
    let mut tail = [0; 8 + RECORD_FOOTER_LEN];
    tail[..8].copy_from_slice(&(RECORD_FOOTER_LEN as u64).to_le_bytes());
    tail[8..].copy_from_slice(footer);
    record_hasher.update(&head).update(payload).update(&tail);
    (payload_digest, *record_hasher.finalize().as_bytes())
}

#[cfg(test)]
#[test]
fn grouped_integrity_inputs_preserve_both_digests() {
    for (kind, context) in [
        (RecordKind::Put, DOMAIN_CONTEXT_PUT_RECORD),
        (RecordKind::Delete, DOMAIN_CONTEXT_DELETE_RECORD),
        (RecordKind::Retire, DOMAIN_CONTEXT_DELETE_RECORD),
    ] {
        for size in [0, 3, 963, 964, 965, 32 * 1024, 128 * 1024] {
            let payload: Vec<_> = (0..size).map(|i| (i * 13 + i / 11) as u8).collect();
            let record = Header {
                format_version: 3,
                raw_window_epoch: 7,
                raw_receipt_parent: Some(11),
                raw_receipt_prepared: false,
                kind,
                sequence: 23,
                key: [0x90; 32],
                payload_len: size as u64,
                payload_checksum: checksum64(&payload),
                compression_algorithm: 0,
            };
            let header = [0x47; RECORD_HEADER_LEN];
            let footer = [0x59; RECORD_FOOTER_LEN];
            let mut reference = blake3::Hasher::new_derive_key(context);
            reference.update(&record.format_version.to_le_bytes());
            reference.update(&record.kind.as_u16().to_le_bytes());
            reference.update(&record.sequence.to_le_bytes());
            reference.update(&record.payload_len.to_le_bytes());
            reference.update(&record.payload_checksum.to_le_bytes());
            reference.update(&record.key);
            let digest = |h: &blake3::Hasher, p: &[u8]| *h.clone().update(p).finalize().as_bytes();
            let payload_digest = digest(&reference, &payload);
            reference.update(&payload_digest);
            reference.update(&(RECORD_HEADER_LEN as u64).to_le_bytes());
            reference.update(&header);
            reference.update(&payload);
            reference.update(&(RECORD_FOOTER_LEN as u64).to_le_bytes());
            reference.update(&footer);
            assert_eq!(integrity_digests(&mut blake3::Hasher::new_derive_key(context), digest,
                                        record, &header, &payload, &footer),
                       (payload_digest, *reference.finalize().as_bytes()));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Trailer {
    pub format_version: u16,
    pub digest_suite: u16,
    pub payload_digest: [u8; 32],
    pub record_digest: [u8; 32],
    pub shard_count: u8,
    pub shard_index: u8,
    pub ec_k: u8,
    pub ec_m: u8,
}

/// Encode the exact durable production trailer for a framed record.
pub(crate) fn encode_trailer(trailer: &Trailer) -> [u8; INTEGRITY_TRAILER_V2_LEN] {
    let mut out = [0; INTEGRITY_TRAILER_V2_LEN];
    out[..8].copy_from_slice(&INTEGRITY_TRAILER_V2_MAGIC_BYTES);
    write_u16(&mut out[8..10], trailer.format_version);
    write_u16(&mut out[10..12], trailer.digest_suite);
    write_u16(&mut out[12..14], INTEGRITY_TRAILER_V2_LEN as u16);
    out[16..48].copy_from_slice(&trailer.payload_digest);
    out[48..80].copy_from_slice(&trailer.record_digest);
    out[80..84].copy_from_slice(&[
        trailer.shard_count,
        trailer.shard_index,
        trailer.ec_k,
        trailer.ec_m,
    ]);
    out
}

pub(crate) fn decode_trailer(
    src: &[u8; INTEGRITY_TRAILER_V2_LEN],
) -> Result<Trailer, (u64, &'static str)> {
    if src[0..8] != INTEGRITY_TRAILER_V2_MAGIC_BYTES[..] {
        return Err((
            0,
            "production integrity trailer magic does not match local object-store format",
        ));
    }
    let format_version = read_u16(&src[8..10]);
    let digest_suite = read_u16(&src[10..12]);
    if digest_suite != INTEGRITY_TRAILER_V2_DIGEST_SUITE_ID {
        return Err((10, "production integrity digest suite is not supported"));
    }
    let declared_len = read_u16(&src[12..14]);
    if usize::from(declared_len) != INTEGRITY_TRAILER_V2_LEN {
        return Err((12, "production integrity trailer length is not supported"));
    }
    if read_u16(&src[14..16]) != 0 {
        return Err((
            14,
            "production integrity trailer reserved bytes are not zero",
        ));
    }
    if src[84..] != [0; INTEGRITY_TRAILER_V2_LEN - 84] {
        return Err((84, "production integrity trailer padding is not zero"));
    }
    let payload_digest = src[16..48].try_into().unwrap();
    let record_digest = src[48..80].try_into().unwrap();
    let shard_count = src[80];
    let shard_index = src[81];
    let ec_k = src[82];
    let ec_m = src[83];
    Ok(Trailer {
        format_version,
        digest_suite,
        payload_digest,
        record_digest,
        shard_count,
        shard_index,
        ec_k,
        ec_m,
    })
}

pub(crate) fn verify_trailer_header(
    version: u16,
    suite: u16,
    expected_version: u16,
) -> Result<(), &'static str> {
    if version != expected_version {
        return Err("production integrity trailer version does not match record version");
    }
    if suite != INTEGRITY_TRAILER_V2_DIGEST_SUITE_ID {
        return Err("production integrity digest suite is not supported");
    }
    Ok(())
}
