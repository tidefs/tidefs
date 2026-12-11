// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Canonical v1 root descriptor sectors. The returned fields are not an
//! admitted root: callers check placements, retained history, and frames.
use super::{
    member_label::MemberIdentity,
    wire::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES},
};
use core::num::NonZeroU64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolTree {
    Catalog,
    Allocator,
    Lifecycle,
}
pub const ROLES: [PoolTree; 3] = [PoolTree::Catalog, PoolTree::Allocator, PoolTree::Lifecycle];

impl PoolTree {
    /// A pool-scoped metadata identity, never an address on the backing device.
    pub fn key(self, pool: [u8; 16], revision: NonZeroU64) -> FrameKey {
        let mut id = [0; 16];
        id[..12].copy_from_slice(b"TIDE:POOL:v1");
        id[15] = match self {
            Self::Catalog => 1,
            Self::Allocator => 2,
            Self::Lifecycle => 3,
        };
        FrameKey {
            kind: Kind::Metadata,
            object: ObjectId(id),
            version: revision.get(),
            ordinal: 0,
            dataset: DatasetId(pool),
        }
    }
}

pub const fn slot_offset(generation: u64) -> u64 {
    (1 + generation % 2) * FRAME_BYTES as u64
}

/// The two physical descriptor copies are an ordered publication boundary.
/// The backend confirms a copy only after write, sync and exact readback.
/// Callers must fence before entering and publish their in-memory head only
/// after success. An uncertain confirmation is not permission to retry.
pub fn confirm_pair<E>(
    backup: u64,
    primary: u64,
    mut confirm: impl FnMut(u64, bool) -> Result<(), E>,
) -> Result<(), E> {
    include!("publish_copies.inc")
}

pub const CHECKSUM: usize = FRAME_BYTES - 32;
const REF_START: usize = 136;
const REF_BYTES: usize = 64;
const FIELDS: usize = REF_START + 3 * REF_BYTES;
/// Start of the checked zero suffix. A redo envelope starts here instead.
pub const RESERVED_START: usize = FIELDS;
type Sector = [u8; FRAME_BYTES];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reference {
    pub offset: u64,
    pub allocation_generation: NonZeroU64,
    pub version: NonZeroU64,
    pub payload_len: u32,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Descriptor {
    pub generation: NonZeroU64,
    pub parent: [u8; 32],
    pub refs: [Reference; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
// Keep the checked descriptor by value: it is bounded independently of
// the sector size, and the same parser must work without an allocator.
#[allow(clippy::large_enum_variant)]
pub enum Decoded {
    Blank,
    BadChecksum,
    Present {
        descriptor: Descriptor,
        digest: [u8; 32],
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidDescriptor;

fn configuration(id: MemberIdentity, hash: &impl Fn(&[u8]) -> [u8; 32]) -> [u8; 32] {
    const TAG: &[u8] = b"TideFS single-member topology v1\0";
    let mut bytes = [0; TAG.len() + 32];
    bytes[..TAG.len()].copy_from_slice(TAG);
    bytes[TAG.len()..TAG.len() + 16].copy_from_slice(&id.pool);
    bytes[TAG.len() + 16..].copy_from_slice(&id.member);
    hash(&bytes)
}

fn encode_fields(
    id: MemberIdentity,
    d: Descriptor,
    topology: [u8; 32],
) -> [u8; FIELDS] {
    let mut s = [0; FIELDS];
    s[..8].copy_from_slice(b"TIDEROOT");
    s[8..10].copy_from_slice(&1u16.to_le_bytes());
    s[16..32].copy_from_slice(&id.pool);
    s[32..48].copy_from_slice(&id.member);
    s[48..56].copy_from_slice(&1u64.to_le_bytes());
    s[56..64].copy_from_slice(&d.generation.get().to_le_bytes());
    s[64..72].copy_from_slice(&(d.generation.get() - 1).to_le_bytes());
    s[72..104].copy_from_slice(&d.parent);
    s[104..136].copy_from_slice(&topology);
    for (i, p) in d.refs.iter().enumerate() {
        let o = REF_START + i * REF_BYTES;
        s[o..o + 8].copy_from_slice(&p.offset.to_le_bytes());
        s[o + 8..o + 16].copy_from_slice(&p.allocation_generation.get().to_le_bytes());
        s[o + 16..o + 24].copy_from_slice(&p.version.get().to_le_bytes());
        s[o + 24..o + 28].copy_from_slice(&p.payload_len.to_le_bytes());
        s[o + 28..o + 30].copy_from_slice(&2u16.to_le_bytes());
        s[o + 32..o + 64].copy_from_slice(&p.digest);
    }
    s
}

pub fn encode_into(
    id: MemberIdentity,
    d: Descriptor,
    s: &mut Sector,
    hash: impl Fn(&[u8]) -> [u8; 32],
) {
    s[..FIELDS].copy_from_slice(&encode_fields(id, d, configuration(id, &hash)));
    s[FIELDS..CHECKSUM].fill(0);
    let digest = hash(&s[..CHECKSUM]);
    s[CHECKSUM..].copy_from_slice(&digest);
}

/// Blank or torn sectors may be interpreted by the caller's retained-root
/// resolver. A checksummed but noncanonical sector is always an error.
pub fn decode(
    s: &Sector,
    id: MemberIdentity,
    parity: u64,
    hash: impl Fn(&[u8]) -> [u8; 32],
) -> Result<Decoded, InvalidDescriptor> {
    decode_checked(s, id, parity, &hash, || configuration(id, &hash))
}

/// Decode several fresh sectors for one held member identity. Only its
/// topology digest is shared; each sector still uses an independent checksum.
/// The hash provider must implement deterministic BLAKE3.
pub struct RootDecoder<H> {
    id: MemberIdentity,
    topology: [u8; 32],
    hash: H,
}

impl<H: Fn(&[u8]) -> [u8; 32]> RootDecoder<H> {
    pub fn new(id: MemberIdentity, hash: H) -> Self {
        Self {
            id,
            topology: configuration(id, &hash),
            hash,
        }
    }

    pub fn decode(&self, s: &Sector, parity: u64) -> Result<Decoded, InvalidDescriptor> {
        decode_checked(s, self.id, parity, &self.hash, || self.topology)
    }
}

fn decode_checked(
    s: &Sector,
    id: MemberIdentity,
    parity: u64,
    hash: &impl Fn(&[u8]) -> [u8; 32],
    topology: impl FnOnce() -> [u8; 32],
) -> Result<Decoded, InvalidDescriptor> {
    if s.iter().all(|&b| b == 0) {
        return Ok(Decoded::Blank);
    }
    let digest = hash(&s[..CHECKSUM]);
    if s[CHECKSUM..] != digest {
        return Ok(Decoded::BadChecksum);
    }
    let le_u64 = |i| u64::from_le_bytes(s[i..i + 8].try_into().unwrap());
    let nz = |i| NonZeroU64::new(le_u64(i)).ok_or(InvalidDescriptor);
    let generation = nz(56)?;
    let parent = s[72..104].try_into().unwrap();
    if generation.get() % 2 != parity || (generation == NonZeroU64::MIN && parent != [0; 32]) {
        return Err(InvalidDescriptor);
    }
    let reference = |i| -> Result<Reference, InvalidDescriptor> {
        let o = REF_START + i * REF_BYTES;
        Ok(Reference {
            offset: le_u64(o),
            allocation_generation: nz(o + 8)?,
            version: nz(o + 16)?,
            payload_len: u32::from_le_bytes(s[o + 24..o + 28].try_into().unwrap()),
            digest: s[o + 32..o + 64].try_into().unwrap(),
        })
    };
    let descriptor = Descriptor {
        generation,
        parent,
        refs: [reference(0)?, reference(1)?, reference(2)?],
    };
    let fields = encode_fields(id, descriptor, topology());
    if !include!("root_body_matches.inc") {
        return Err(InvalidDescriptor);
    }
    Ok(Decoded::Present { descriptor, digest })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(s: &[u8]) -> [u8; 32] {
        *blake3::hash(s).as_bytes()
    }

    #[test]
    fn root_wire_distinguishes_damage_from_checksummed_invalid_descriptor() {
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let r = Reference {
            offset: 1 << 20,
            allocation_generation: NonZeroU64::MIN,
            version: NonZeroU64::MIN,
            payload_len: 32,
            digest: [3; 32],
        };
        let d = Descriptor {
            generation: NonZeroU64::MIN,
            parent: [0; 32],
            refs: [r, r, r],
        };
        let mut s = [0; FRAME_BYTES];
        let decoder = RootDecoder::new(id, hash);
        assert_eq!(decode(&s, id, 1, hash), Ok(Decoded::Blank));
        assert_eq!(decoder.decode(&s, 1), Ok(Decoded::Blank));
        encode_into(id, d, &mut s, hash);
        assert_eq!(
            decode(&s, id, 1, hash),
            Ok(Decoded::Present {
                descriptor: d,
                digest: hash(&s[..CHECKSUM])
            })
        );
        assert_eq!(decoder.decode(&s, 1), decode(&s, id, 1, hash));
        assert_eq!(decode(&s, id, 0, hash), Err(InvalidDescriptor));
        assert_eq!(decoder.decode(&s, 0), Err(InvalidDescriptor));
        let other_id = MemberIdentity { member: [4; 16], ..id };
        assert_eq!(RootDecoder::new(other_id, hash).decode(&s, 1), Err(InvalidDescriptor));
        for i in [
            9,
            15,
            16,
            47,
            48,
            65,
            73,
            104,
            REF_START + 30,
            FIELDS,
            CHECKSUM - 1,
        ] {
            let mut other = s;
            other[i] ^= 0x80;
            assert_eq!(decode(&other, id, 1, hash), Ok(Decoded::BadChecksum));
            assert_eq!(decoder.decode(&other, 1), Ok(Decoded::BadChecksum));
            let digest = hash(&other[..CHECKSUM]);
            other[CHECKSUM..].copy_from_slice(&digest);
            assert_eq!(decode(&other, id, 1, hash), Err(InvalidDescriptor));
            assert_eq!(decoder.decode(&other, 1), Err(InvalidDescriptor));
        }
    }
}
