// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read-only continuation on the publishing port. The import supplies
//! all ranges; even a corrupt header cannot enlarge a read or redirect it.
use super::{Image, MAX_IMAGE, Offer, Op, Pending, invalid, service};
use crate::record_wire::RECORD_HEADER_LEN;
use crate::store::LocalObjectStore;
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

// Six complete frames (two pairs, receipt, ceiling) and five selectors.
const ROW: usize = 12;
pub(super) const WIRE: usize = ROW * 11;
const _: () = assert!(WIRE <= super::RELOCATE_METADATA);
const FRAME: u32 = 1 << 31;

#[derive(Default)]
struct Bound { count: usize, total: usize }

impl Bound {
    fn add(&mut self, offset: u64, len: usize, frame: bool) -> io::Result<()> {
        if self.count >= WIRE / ROW || len == 0 || len > MAX_IMAGE - self.total
            || offset > i64::MAX as u64 - len as u64 || frame && len <= RECORD_HEADER_LEN
        { return Err(invalid("invalid member observation range")); }
        self.count += 1;
        self.total += len;
        Ok(())
    }
}

pub(crate) struct MemberReads {
    wire: [u8; WIRE],
    bound: Bound,
}

impl MemberReads {
    pub(crate) fn new() -> Self { Self { wire: [0; WIRE], bound: Bound::default() } }

    pub(crate) fn push(&mut self, (offset, len): (u64, usize), frame: bool) -> io::Result<()> {
        let at = self.bound.count * ROW;
        self.bound.add(offset, len, frame)?;
        self.wire[at..at + 8].copy_from_slice(&offset.to_le_bytes());
        let field = len as u32 | if frame { FRAME } else { 0 };
        self.wire[at + 8..at + ROW].copy_from_slice(&field.to_le_bytes());
        Ok(())
    }

    pub(crate) fn post(self, offer: Offer, member: &File) -> io::Result<Pending> {
        offer.post_packet(Op::Observe, Some(member), [(0, self.bound.total), (0, 0)],
            None, None, None, Some(&self.wire))
    }
}

fn rows(packet: &[u8]) -> impl Iterator<Item = (u64, usize, bool)> + '_ {
    packet.chunks_exact(ROW).map(|row| {
        let offset = u64::from_le_bytes(row[..8].try_into().unwrap());
        let len = u32::from_le_bytes(row[8..].try_into().unwrap());
        (offset, (len & !FRAME) as usize, len & FRAME != 0)
    })
}

pub(super) fn execute(rights: [Option<OwnedFd>; 4], packet: &[u8], len: usize, work: &mut service::Work)
    -> io::Result<Image>
{
    let [Some(_claim), Some(fd), None, None] = rights else { return Err(invalid("invalid observation loan")); };
    if packet.len() != WIRE || !(1..=MAX_IMAGE).contains(&len) { return Err(invalid("wrong observation size")); }
    let member = File::from(fd);
    let meta = member.metadata()?;
    service::validate_member(&member, &meta, true)?;
    let end = if meta.is_file() { meta.len() } else { tidefs_pool_scan::retained_block_capacity_bytes(&member)? };
    let mut bound = Bound::default();
    for (i, (at, n, frame)) in rows(packet).enumerate() {
        if (at, n, frame) == (0, 0, false) { continue; }
        if i != bound.count || bound.add(at, n, frame).is_err() || at + n as u64 > end {
            return Err(invalid("noncontiguous plan or range outside member"));
        }
    }
    if bound.total != len { return Err(invalid("wrong observation size")); }
    // Map and seal only the service's own fixed-size output. Not even a
    // writable description of the input member crosses this boundary.
    Image::initialize(len, |dest| {
        let mut used = 0;
        for (at, n, frame) in rows(packet).take(bound.count) {
            let out = &mut dest[used..used + n];
            used += n;
            if !frame {
                work.attempt(n);
                if member.read_at(out, at)? != n { return Err(io::ErrorKind::UnexpectedEof.into()); }
                continue;
            }
            // Same recovery transfer policy as the Store. Only a failed
            // small *transfer* permits a split read, never a bad checksum.
            if n <= LocalObjectStore::SMALL_RAW_FRAME_BYTES {
                work.attempt(n);
                if member.read_exact_at(out, at).is_ok() { continue; }
            }
            let (header, tail) = out.split_at_mut(RECORD_HEADER_LEN);
            work.attempt(header.len());
            member.read_exact_at(header, at)?;
            work.attempt(tail.len());
            member.read_exact_at(tail, at + RECORD_HEADER_LEN as u64)?;
        }
        Ok(used)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_cannot_escape_the_original_grant() {
        let mut reads = MemberReads::new();
        assert!(reads.push((u64::MAX, 1), false).is_err());
        assert!(reads.push((0, 0), false).is_err());
        assert!(reads.push((1, RECORD_HEADER_LEN), true).is_err());
        for at in 0..10 { reads.push((at, 1), false).unwrap(); }
        assert!(reads.push((10, MAX_IMAGE - 9), true).is_err());
        reads.push((10, MAX_IMAGE - 10), true).unwrap();
        assert!(reads.push((0, 1), false).is_err());
        assert_eq!(rows(&reads.wire).last().unwrap(), (10, MAX_IMAGE - 10, true));
    }
}
