// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Replayable v1 root envelopes. A decoded header is only an observation:
//! callers still authenticate the corresponding frames and retained history.
use super::{
    member_label::{MemberIdentity, LABEL_AREA_BYTES},
    redo_layout::{self, MAX_ROWS},
    root_wire::{self, Decoded, Descriptor, CHECKSUM},
    wire::FRAME_BYTES,
};
use core::num::NonZeroU64;

type Sector = [u8; FRAME_BYTES];
const START: usize = root_wire::RESERVED_START;
const ROWS: usize = START + 8;
const ROW_BYTES: usize = 40;
const END: usize = ROWS + MAX_ROWS * ROW_BYTES;
const _: () = assert!(END < CHECKSUM);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidHeader;

fn u64_at(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().unwrap())
}

/// Iterate the bounded row fields without accepting the header as valid.
/// Use `decode` before interpreting offsets and digests from media.
pub fn rows(header: &Sector) -> Option<impl ExactSizeIterator<Item = (u64, &[u8])>> {
    let n = usize::from(header[START]);
    (n <= MAX_ROWS).then(|| {
        header[ROWS..ROWS + n * ROW_BYTES]
            .chunks_exact(ROW_BYTES)
            .map(|row| (u64_at(row), &row[8..]))
    })
}

fn sign(header: &mut Sector, hash: &impl Fn(&[u8]) -> [u8; 32]) {
    let digest = hash(&header[..CHECKSUM]);
    header[CHECKSUM..].copy_from_slice(&digest);
}

/// Bind an already encoded canonical root descriptor to its exact batch.
/// The caller constructs and validates the batch before sealing it.
pub fn bind(
    header: &mut Sector,
    frames: impl ExactSizeIterator<Item = (u64, [u8; 32])>,
    hash: impl Fn(&[u8]) -> [u8; 32],
) {
    let n = frames.len();
    assert!(n <= MAX_ROWS);
    header[START..CHECKSUM].fill(0);
    header[START] = n as u8;
    for (row, (offset, digest)) in header[ROWS..END].chunks_exact_mut(ROW_BYTES).zip(frames) {
        row[..8].copy_from_slice(&offset.to_le_bytes());
        row[8..].copy_from_slice(&digest);
    }
    sign(header, &hash);
}

/// I/O against the exclusive member whose arena frames were already staged.
/// Stores and reads are exact. A successful stabilization makes all preceding
/// stores durable before a later store can be submitted.
pub trait SealIo {
    type Error;

    fn store(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Self::Error>;
    fn stabilize(&mut self) -> Result<(), Self::Error>;
    fn read(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Self::Error>;
}

#[derive(Debug, Eq, PartialEq)]
pub enum SealError<E> {
    Bounds,
    Io(E),
    Readback,
}

/// Publish one already validated, bound checkpoint package. No data move,
/// allocator grant or root selection is implicit in this receipt. On any
/// uncertain error the owner must fence and recover, even if a complete
/// successor later survives on one mirror. A package with no rows references
/// an already stable graph. Scratch is supplied by the caller.
pub fn publish<P: SealIo>(
    generation: NonZeroU64,
    arena_end: u64,
    package: &[u8],
    readback: &mut [u8],
    port: &mut P,
) -> Result<(), SealError<P::Error>> {
    let header = package.get(..FRAME_BYTES).ok_or(SealError::Bounds)?;
    let n = usize::from(header[START]);
    if n > MAX_ROWS
        || package.len() != (n + 1) * FRAME_BYTES
        || u64_at(&header[56..]) != generation.get()
        || arena_end <= LABEL_AREA_BYTES
        || arena_end % FRAME_BYTES as u64 != 0
        || arena_end.checked_add(LABEL_AREA_BYTES).is_none()
    {
        return Err(SealError::Bounds);
    }
    let readback = readback.get_mut(..package.len()).ok_or(SealError::Bounds)?;
    // The full bounded package fits in one slot wholly within the label.
    let primary = redo_layout::relative(generation);
    let backup = arena_end + primary;
    // A surviving primary is evidence of publication. Do not submit a
    // primary that depends on unstabilized bodies: program order alone
    // does not prevent writeback from making the header durable first.
    include!("redo_publish.inc");
    for (offset, expected) in [(backup, package), (primary, header)] {
        let observed = &mut readback[..expected.len()];
        port.read(offset, observed).map_err(SealError::Io)?;
        if observed != expected {
            return Err(SealError::Readback);
        }
    }
    Ok(())
}

/// Check a single header at `relative_offset` on either mirror. `arena_end`
/// is the start of the already validated backup label area. `body` is
/// independent sector scratch so callers need not allocate on the stack.
/// Blank and checksum-damaged copies are absent; authenticated but malformed
/// headers are not. Return the plain root descriptor and its plain digest,
/// not the checksum of the redo envelope.
pub fn decode(
    header: &Sector,
    body: &mut Sector,
    id: MemberIdentity,
    arena_end: u64,
    relative_offset: u64,
    hash: impl Fn(&[u8]) -> [u8; 32],
) -> Result<Option<(Descriptor, [u8; 32])>, InvalidHeader> {
    if header.iter().all(|&b| b == 0) || hash(&header[..CHECKSUM]) != header[CHECKSUM..] {
        return Ok(None);
    }
    let n = usize::from(header[START]);
    if n > MAX_ROWS
        || header[START + 1..START + 8].iter().any(|&b| b != 0)
        || header[ROWS + n * ROW_BYTES..CHECKSUM]
            .iter()
            .any(|&b| b != 0)
    {
        return Err(InvalidHeader);
    }
    let mut seen = &header[ROWS..ROWS];
    for (offset, _) in rows(header).ok_or(InvalidHeader)? {
        if offset % FRAME_BYTES as u64 != 0
            || !(LABEL_AREA_BYTES..arena_end).contains(&offset)
            || seen.chunks_exact(ROW_BYTES).any(|p| u64_at(p) == offset)
        {
            return Err(InvalidHeader);
        }
        seen = &header[ROWS..ROWS + seen.len() + ROW_BYTES];
    }
    let generation = NonZeroU64::new(u64_at(&header[56..])).ok_or(InvalidHeader)?;
    if redo_layout::relative(generation) != relative_offset {
        return Err(InvalidHeader);
    }
    body.copy_from_slice(header);
    body[START..END].fill(0);
    sign(body, &hash);
    match root_wire::decode(body, id, generation.get() % 2, hash) {
        Ok(Decoded::Present { descriptor, digest }) => Ok(Some((descriptor, digest))),
        _ => Err(InvalidHeader),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use root_wire::Reference;

    const ID: MemberIdentity = MemberIdentity {
        pool: [1; 16],
        member: [2; 16],
    };
    const ARENA: u64 = 2 * LABEL_AREA_BYTES;
    const BASE: u64 = LABEL_AREA_BYTES;
    fn hash(s: &[u8]) -> [u8; 32] {
        *blake3::hash(s).as_bytes()
    }

    #[test]
    fn canonical_digest_and_bounded_authenticated_rows() {
        let descriptor = Descriptor {
            generation: NonZeroU64::MIN,
            parent: [0; 32],
            refs: [Reference {
                offset: BASE,
                allocation_generation: NonZeroU64::MIN,
                version: NonZeroU64::MIN,
                payload_len: 1,
                digest: [3; 32],
            }; 3],
        };
        let rel = redo_layout::relative(descriptor.generation);
        let mut plain = [0; FRAME_BYTES];
        root_wire::encode_into(ID, descriptor, &mut plain, hash);
        let expected = plain[CHECKSUM..].try_into().unwrap();
        let mut work = [0; FRAME_BYTES];
        let mut header = plain;
        bind(&mut header, [(BASE, [7; 32])].into_iter(), hash);
        assert_eq!(
            decode(&header, &mut work, ID, ARENA, rel, hash),
            Ok(Some((descriptor, expected)))
        );
        assert_eq!(rows(&header).unwrap().next(), Some((BASE, &[7; 32][..])));
        assert_eq!(work, plain);
        assert_eq!(
            decode(
                &header,
                &mut work,
                ID,
                ARENA,
                redo_layout::slot_start(0),
                hash
            ),
            Err(InvalidHeader)
        );
        header[ROWS] ^= 1;
        assert_eq!(decode(&header, &mut work, ID, ARENA, rel, hash), Ok(None));
        sign(&mut header, &hash);
        assert_eq!(
            decode(&header, &mut work, ID, ARENA, rel, hash),
            Err(InvalidHeader)
        );
        for at in [BASE - FRAME_BYTES as u64, BASE, ARENA] {
            header = plain;
            bind(
                &mut header,
                [(BASE, [7; 32]), (at, [9; 32])].into_iter(),
                hash,
            );
            assert_eq!(
                decode(&header, &mut work, ID, ARENA, rel, hash),
                Err(InvalidHeader)
            );
        }
    }
}
