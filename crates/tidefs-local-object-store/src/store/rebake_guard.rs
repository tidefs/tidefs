// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only recognition of one revision-bound rebake guard sector.
//! Wire: magic, LE version, phase, three reserved bytes, LE revision,
//! LE attempt identity, inventory digest, zero padding, then checksum.

use super::guarded_member_header::{GUARD_BYTES, HEADER_BYTES};

const MAGIC: [u8; 8] = *b"TFSRBG1\0";
const VERSION: u32 = 1;
pub(super) const SECTOR_BYTES: usize = GUARD_BYTES as usize;
const DIGEST_AT: usize = SECTOR_BYTES - 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum State {
    Clear { revision: u64 },
    Preparing,
    Armed,
}

pub(super) fn recognizes_magic(bytes: &[u8; 8]) -> bool {
    *bytes == MAGIC
}

fn checksum(header: &[u8; HEADER_BYTES], start: u64, body: &[u8]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new_derive_key("TideFS rebake guard sector v1");
    hasher.update(header);
    hasher.update(&start.to_le_bytes());
    hasher.update(body);
    hasher.finalize()
}

/// Bind the whole sector to the exact validated raw header and guard offset.
/// No phase grants log or recovery authority at this boundary.
pub(super) fn decode(
    header: &[u8; HEADER_BYTES],
    start: u64,
    sector: &[u8; SECTOR_BYTES],
) -> Result<State, &'static str> {
    if *sector == [0; SECTOR_BYTES] {
        return Err("guarded raw member has a missing rebake guard");
    }
    if sector[..8] != MAGIC || sector[8..12] != VERSION.to_le_bytes() {
        return Err("rebake guard has incompatible magic or version");
    }
    if sector[DIGEST_AT..] != *checksum(header, start, &sector[..DIGEST_AT]).as_bytes() {
        return Err("rebake guard checksum or member binding mismatch");
    }
    if sector[13..16] != [0; 3] || sector[64..DIGEST_AT].iter().any(|byte| *byte != 0) {
        return Err("rebake guard has nonzero reserved bytes");
    }
    let revision = u64::from_le_bytes(sector[16..24].try_into().unwrap());
    let attempt = u64::from_le_bytes(sector[24..32].try_into().unwrap());
    let has_digest = sector[32..64] != [0; 32];
    match sector[12] {
        0 if revision != 0 && attempt == 0 && !has_digest => Ok(State::Clear { revision }),
        1 if attempt >= 2 && attempt == revision && has_digest => Ok(State::Preparing),
        2 if attempt >= 2 && attempt.checked_add(1) == Some(revision) && has_digest => Ok(State::Armed),
        _ => Err("rebake guard has invalid phase, revision or attempt binding"),
    }
}

#[cfg(test)]
pub(super) fn fixture(
    header: &[u8; HEADER_BYTES],
    start: u64,
    phase: u8,
    revision: u64,
    attempt: u64,
    digest: [u8; 32],
) -> [u8; SECTOR_BYTES] {
    let mut sector = [0; SECTOR_BYTES];
    sector[..8].copy_from_slice(&MAGIC);
    sector[8..12].copy_from_slice(&VERSION.to_le_bytes());
    sector[12] = phase;
    sector[16..24].copy_from_slice(&revision.to_le_bytes());
    sector[24..32].copy_from_slice(&attempt.to_le_bytes());
    sector[32..64].copy_from_slice(&digest);
    let sum = checksum(header, start, &sector[..DIGEST_AT]);
    sector[DIGEST_AT..].copy_from_slice(sum.as_bytes());
    sector
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebake_guard_rejects_checksummed_invalid_attempt_states() {
        let header = [9; HEADER_BYTES];
        let start = 2 << 20;
        for (phase, revision, attempt, digest) in [
            (0, 0, 0, [0; 32]),
            (0, 3, 2, [0; 32]),
            (0, 1, 0, [1; 32]),
            (1, 1, 1, [1; 32]),
            (1, 2, 2, [0; 32]),
            (1, 3, 2, [1; 32]),
            (2, 4, 2, [1; 32]),
            (2, 0, u64::MAX, [1; 32]),
            (3, 2, 2, [1; 32]),
        ] {
            let sector = fixture(&header, start, phase, revision, attempt, digest);
            assert_eq!(decode(&header, start, &sector),
                Err("rebake guard has invalid phase, revision or attempt binding"));
        }
        let mut sector = fixture(&header, start, 0, 1, 0, [0; 32]);
        sector[64] = 1;
        let sum = checksum(&header, start, &sector[..DIGEST_AT]);
        sector[DIGEST_AT..].copy_from_slice(sum.as_bytes());
        assert_eq!(decode(&header, start, &sector), Err("rebake guard has nonzero reserved bytes"));
    }
}
