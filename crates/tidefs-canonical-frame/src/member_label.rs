// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Identity sectors shared by member I/O adapters. This check binds the opened
//! extent to its identity, not to an owner, a root, or an active write grant.
use super::wire::FRAME_BYTES;

pub const LABEL_AREA_BYTES: u64 = 1 << 20;
pub const MAX_PACK_SLOTS: u8 = 16;
const CHECKSUM: usize = FRAME_BYTES - 32;
const HEADER: usize = 56;
type Sector = [u8; FRAME_BYTES];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemberIdentity {
    pub pool: [u8; 16],
    pub member: [u8; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    AppendOnly,
    Reclaimable,
    PackSlots(u8),
    Replayable,
}

impl Profile {
    fn decode(b: &[u8]) -> Option<Self> {
        match *b {
            [1, 0, 0, 0, 0, 0, 0, 0] => Some(Self::AppendOnly),
            [1, 0, 0, 1, 0, 0, 0, 0] => Some(Self::Reclaimable),
            [1, 0, slots @ 1..=MAX_PACK_SLOTS, 1, 0, 0, 0, 0] => Some(Self::PackSlots(slots)),
            [1, 0, 0, 1, 1, 0, 0, 0] => Some(Self::Replayable),
            _ => None,
        }
    }

    fn bytes(self) -> [u8; 8] {
        match self {
            Self::AppendOnly => [1, 0, 0, 0, 0, 0, 0, 0],
            Self::Reclaimable => [1, 0, 0, 1, 0, 0, 0, 0],
            Self::PackSlots(n) => [1, 0, n, 1, 0, 0, 0, 0],
            Self::Replayable => [1, 0, 0, 1, 1, 0, 0, 0],
        }
    }
}

pub fn valid_capacity(bytes: u64) -> bool {
    let block = FRAME_BYTES as u64;
    bytes >= 2 * LABEL_AREA_BYTES + block && bytes <= i64::MAX as u64 && bytes % block == 0
}

fn prefix(id: MemberIdentity, capacity: u64, profile: Profile) -> [u8; HEADER] {
    let mut fields = [0; HEADER];
    fields[..8].copy_from_slice(b"TIDEMEM\0");
    fields[8..16].copy_from_slice(&profile.bytes());
    fields[16..32].copy_from_slice(&id.pool);
    fields[32..48].copy_from_slice(&id.member);
    fields[48..].copy_from_slice(&capacity.to_le_bytes());
    fields
}

/// Return the checked append-only free suffix ending at the backup label.
/// Both labels and their descriptor sectors are excluded from append space.
pub fn append_suffix_len(start: u64, end: u64) -> Option<u64> {
    let admitted = start % FRAME_BYTES as u64 == 0 && (LABEL_AREA_BYTES..end).contains(&start);
    include!("append_suffix_len.inc")
}

pub fn encode_into(
    id: MemberIdentity,
    capacity: u64,
    profile: Profile,
    sector: &mut Sector,
    hash: impl FnOnce(&[u8]) -> [u8; 32],
) {
    sector[..HEADER].copy_from_slice(&prefix(id, capacity, profile));
    sector[HEADER..CHECKSUM].fill(0);
    let digest = hash(&sector[..CHECKSUM]);
    sector[CHECKSUM..].copy_from_slice(&digest);
}

fn canonical_body(sector: &Sector, prefix: &[u8; HEADER]) -> bool {
    sector[..HEADER] == *prefix && sector[HEADER..CHECKSUM].iter().all(|&b| b == 0)
}

/// The primary passed the exact body and checksum tests, but no member has
/// been admitted until `confirm_backup` succeeds on the actual backup sector.
#[must_use]
pub struct CheckedPrimary {
    id: MemberIdentity,
    profile: Profile,
    prefix: [u8; HEADER],
    digest: [u8; 32],
}

impl CheckedPrimary {
    pub fn confirm_backup(self, sector: &Sector) -> Option<(MemberIdentity, Profile)> {
        (canonical_body(sector, &self.prefix) && sector[CHECKSUM..] == self.digest)
            .then_some((self.id, self.profile))
    }
}

/// On discovery the primary proposes the identity but cannot choose the size
/// of the opened extent. Neither verification path allocates a sector.
pub fn check_primary(
    sector: &Sector,
    capacity: u64,
    expected: Option<MemberIdentity>,
    hash: impl FnOnce(&[u8]) -> [u8; 32],
) -> Option<CheckedPrimary> {
    if !valid_capacity(capacity) {
        return None;
    }
    let id = expected.unwrap_or_else(|| MemberIdentity {
        pool: sector[16..32].try_into().unwrap(),
        member: sector[32..48].try_into().unwrap(),
    });
    let profile = Profile::decode(&sector[8..16])?;
    let prefix = prefix(id, capacity, profile);
    if !canonical_body(sector, &prefix) {
        return None;
    }
    let digest = hash(&sector[..CHECKSUM]);
    (sector[CHECKSUM..] == digest).then_some(CheckedPrimary {
        id,
        profile,
        prefix,
        digest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(b: &[u8]) -> [u8; 32] {
        *blake3::hash(b).as_bytes()
    }

    #[test]
    fn both_copies_must_match_the_measured_extent_and_canonical_encoding() {
        let id = MemberIdentity {
            pool: [19; 16],
            member: [20; 16],
        };
        let capacity = 3 * LABEL_AREA_BYTES;
        for profile in [
            Profile::AppendOnly,
            Profile::Reclaimable,
            Profile::Replayable,
        ]
        .into_iter()
        .chain((1..=MAX_PACK_SLOTS).map(Profile::PackSlots))
        {
            let mut s = [0xff; FRAME_BYTES];
            encode_into(id, capacity, profile, &mut s, hash);
            let primary = || check_primary(&s, capacity, None, hash).unwrap();
            assert_eq!(primary().confirm_backup(&s), Some((id, profile)));
            assert!(check_primary(&s, capacity + FRAME_BYTES as u64, Some(id), hash).is_none());
            assert!(check_primary(
                &s,
                capacity,
                Some(MemberIdentity {
                    pool: [0; 16],
                    ..id
                }),
                hash
            )
            .is_none());
            for i in [0, 10, 12, 16, 32, 48, 56, CHECKSUM - 1, CHECKSUM] {
                let mut other = s;
                other[i] ^= 0x80;
                assert!(primary().confirm_backup(&other).is_none());
                assert!(check_primary(&other, capacity, Some(id), hash).is_none());
            }
            // Correctly re-hashing a nonzero reserved byte is still invalid.
            let mut other = s;
            other[HEADER] = 1;
            let digest = hash(&other[..CHECKSUM]);
            other[CHECKSUM..].copy_from_slice(&digest);
            assert!(check_primary(&other, capacity, None, hash).is_none());
        }
    }
}
