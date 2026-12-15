// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io, wide, word, Cache, Frame, Grant, Response, HEADER, SECTOR, TAG};
use tidefs_guest_ring::{Reply, Request};
use tidefs_guest_volume::{mediated_request, StableIo};

/// Authenticated header-only discard request.
pub const DISCARD: u8 = 6;
/// Authenticated header-only mapping-preserving zero request.
pub const WRITE_ZEROES: u8 = 7;
const DISCARD_ALIGNMENT: u64 = 8;
const REFUSED: u8 = 8;

/// Only an OUT rejected before staging bytes may use this result. A failed
/// publication or an unknown outcome is an ordinary error and fences the link.
#[derive(Debug)]
pub(crate) struct EditNotAdmitted;

impl std::fmt::Display for EditNotAdmitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("named Pool refused the block edit before staging")
    }
}
impl std::error::Error for EditNotAdmitted {}

/// Exclusive pin. `write_at` includes publication, even without FLUSH.
pub trait Volume: StableIo {
    fn read_only(&self) -> bool;
    fn capacity(&self) -> u64;
    fn generation(&self) -> u64;
    /// Remove canonical 4 KiB mappings and verify stable publication.
    fn discard(&mut self, _first: u64, _blocks: u64) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Zero the byte range without releasing existing mappings.
    fn write_zeroes(&mut self, _at: u64, _len: usize) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

pub struct Block {
    grant: Grant,
    serial: [u8; 20],
    id: u64,
    next: usize,
    operation: [u8; 12],
    flags: [u8; 2],
    data: Vec<u8>,
    cache: Cache,
    failed: bool,
}

impl Block {
    pub fn new(grant: Grant, serial: [u8; 20]) -> Self {
        Self {
            grant,
            serial,
            id: 0,
            next: 0,
            operation: [0; 12],
            flags: [0; 2],
            data: Vec::new(),
            cache: Cache::default(),
            failed: false,
        }
    }
    pub fn generation(&self) -> u64 {
        self.grant.generation
    }
    pub fn drained(&self) -> bool {
        !self.failed && self.next == 0
    }

    /// `None` drops foreign traffic. Any error permanently ends this session.
    pub fn exchange(
        &mut self,
        disk: &mut impl Volume,
        bytes: &[u8],
    ) -> io::Result<Option<Response<'_>>> {
        if self.failed {
            return Err(io::Error::other("block session fenced"));
        }
        let Some(frame) = self.grant.admit(bytes) else {
            return Ok(None);
        };
        let body = frame.body;
        if &body[16..24] != b"TIDEBLK1" || body[104..124] != self.serial {
            return Ok(None);
        }
        // Retry before comparing generations: publication may already have
        // moved the root past the generation in the original request.
        let repeated = self.cache.hit(&frame);
        let mut operation = None;
        if !repeated {
            self.failed = true;
            operation = self.accept(disk, &frame)?;
            self.failed = false;
        }
        Ok(Some(Response {
            bytes: &self.cache.answer,
            repeated,
            operation,
        }))
    }

    fn accept(
        &mut self,
        disk: &mut impl Volume,
        frame: &Frame<'_>,
    ) -> io::Result<Option<(u8, u64, usize)>> {
        let body = frame.body;
        let id = wide(body, 40);
        let sector = wide(body, 48);
        let length = word(body, 56);
        let part = u16::from_le_bytes(body[60..62].try_into().unwrap()) as usize;
        let op = body[62];
        let flush = body[63] == 4;
        let read_only = disk.read_only();
        let range_edit = matches!(op, DISCARD | WRITE_ZEROES);
        if read_only && (op == 1 || range_edit) {
            // Fail before buffering or acknowledging even the first sector.
            return Err(io::Error::other("write on a read-only attachment"));
        }
        let count = length / SECTOR;
        let valid = match op {
            0 | 1 => {
                (1..=256).contains(&count)
                    && length == count * SECTOR
                    && part < count
                    && sector
                        .checked_add(count as u64)
                        .is_some_and(|end| end <= disk.capacity() / 512)
            }
            2 => flush && sector == 0 && length == 0 && part == 0,
            DISCARD | WRITE_ZEROES => {
                (1..=256).contains(&count)
                    && length == count * SECTOR
                    && (op != DISCARD
                        || (count % DISCARD_ALIGNMENT as usize == 0
                            && sector % DISCARD_ALIGNMENT == 0))
                    && part == 0
                    && sector
                        .checked_add(count as u64)
                        .is_some_and(|end| end <= disk.capacity() / 512)
            }
            _ => false,
        };
        if !valid
            || !matches!(body[63], 0 | 4)
            || body[124..128] != [0; 4]
            || wide(body, 96) != self.grant.generation
            || disk.generation() != self.grant.generation
            || body.len() != HEADER + if op == 1 { SECTOR } else { 0 }
        {
            return Err(io::Error::other("wrong operation or volume version"));
        }
        if part == 0 {
            if self.next != 0 || id <= self.id || body[64..96] != [0; TAG] {
                return Err(io::Error::other("stale or overlapping operation"));
            }
            self.id = id;
            self.operation.copy_from_slice(&body[48..60]);
            self.flags.copy_from_slice(&body[62..64]);
            self.data.clear();
        } else if part != self.next
            || id != self.id
            || body[48..60] != self.operation
            || body[62..64] != self.flags
            || body[64..96] != self.cache.tag
        {
            return Err(io::Error::other("broken sector sequence"));
        }
        if op == 1 {
            self.data.extend_from_slice(&body[HEADER..]);
        }
        let terminal = range_edit || part + 1 >= count;
        let mut operation = None;
        if (op == 0 && part == 0) || (op != 0 && terminal) {
            let data = if op == 1 || range_edit {
                // The complete sector range is already validated above.
                let result = match op {
                    DISCARD => disk.discard(
                        sector / DISCARD_ALIGNMENT,
                        count as u64 / DISCARD_ALIGNMENT,
                    ),
                    WRITE_ZEROES => {
                        let offset = sector
                            .checked_mul(SECTOR as u64)
                            .ok_or_else(|| io::Error::other("zero range offset overflow"))?;
                        disk.write_zeroes(offset, length)
                    }
                    _ => disk.write_at(sector * SECTOR as u64, &self.data),
                };
                if let Err(error) = result {
                    if !error.get_ref().is_some_and(|cause| cause.is::<EditNotAdmitted>()) {
                        return Err(error);
                    }
                    if disk.generation() != self.grant.generation {
                        return Err(io::Error::other("refused block edit changed the volume generation"));
                    }
                    self.data.clear();
                    self.next = 0;
                    self.cache.reply(frame, &self.grant, false)[63] |= REFUSED;
                    self.cache.sign(&self.grant);
                    return Ok(None);
                }
                Vec::new()
            } else {
                let request = Request {
                    kind: if op == 2 { 4 } else { op as u32 },
                    sector,
                    input: std::mem::take(&mut self.data),
                    output_len: if op == 0 { length } else { 0 },
                };
                let Reply::Ok(data) = mediated_request(
                    request,
                    disk.capacity(),
                    self.serial,
                    flush,
                    !read_only,
                    disk,
                ) else {
                    return Err(io::Error::other("volume operation failed"));
                };
                data
            };
            if disk.generation() < self.grant.generation
                || ((read_only || op == 0) && disk.generation() != self.grant.generation)
            {
                return Err(io::Error::other("invalid volume publication"));
            }
            operation = Some((op, sector, length));
            self.grant.generation = disk.generation();
            self.data = data;
        }
        self.next = if terminal { 0 } else { part + 1 };
        let reply = self.cache.reply(frame, &self.grant, terminal && op != 0);
        if op == 0 {
            reply.extend_from_slice(&self.data[part * SECTOR..(part + 1) * SECTOR]);
        }
        self.cache.sign(&self.grant);
        Ok(operation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ReadOnly;
    impl Volume for ReadOnly {
        fn read_only(&self) -> bool {
            true
        }
        fn capacity(&self) -> u64 {
            4096
        }
        fn generation(&self) -> u64 {
            1
        }
    }
    impl StableIo for ReadOnly {
        fn read_at(&mut self, _: u64, _: usize) -> io::Result<Vec<u8>> {
            unreachable!()
        }
        fn write_at(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
            panic!("read-only write")
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("read-only publication")
        }
    }

    #[test]
    fn read_only_flush_and_write_refusal() {
        let card = [2, 0, 0, 0, 0, 1];
        let owner = [2, 0, 0, 0, 0, 2];
        let key = [7; 32];
        let serial = [9; 20];
        let mut block = Block::new(Grant::new(card, owner, 1, 1, 1, key).unwrap(), serial);
        let mut packet = [0u8; HEADER + SECTOR + TAG];
        packet[..6].copy_from_slice(&owner);
        packet[6..12].copy_from_slice(&card);
        packet[12..16].copy_from_slice(&[0x88, 0xb5, 1, 1]);
        packet[16..24].copy_from_slice(b"TIDEBLK1");
        for offset in [24, 32, 40, 96] {
            packet[offset] = 1;
        }
        packet[104..124].copy_from_slice(&serial);
        packet[62] = 2;
        packet[63] = 4;
        let tag = blake3::keyed_hash(&key, &packet[..HEADER]);
        packet[HEADER..HEADER + TAG].copy_from_slice(tag.as_bytes());
        let reply = block
            .exchange(&mut ReadOnly, &packet[..HEADER + TAG])
            .unwrap()
            .unwrap();
        assert_eq!(reply.operation, Some((2, 0, 0)));
        assert_ne!(reply.bytes[63] & 2, 0);
        packet[40] = 2;
        packet[62] = 1;
        packet[56..60].copy_from_slice(&1024u32.to_le_bytes());
        let tag = blake3::keyed_hash(&key, &packet[..HEADER + SECTOR]);
        packet[HEADER + SECTOR..].copy_from_slice(tag.as_bytes());
        assert!(block.exchange(&mut ReadOnly, &packet).is_err());
        assert!(block.data.is_empty() && !block.drained());
        assert!(block.exchange(&mut ReadOnly, &packet).is_err());
    }

    #[test]
    fn discard_retry_reuses_the_stable_receipt() {
        #[derive(Default)]
        struct Disk(u64);
        impl StableIo for Disk {
            fn read_at(&mut self, _: u64, _: usize) -> io::Result<Vec<u8>> {
                unreachable!()
            }
            fn write_at(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
                unreachable!()
            }
            fn flush(&mut self) -> io::Result<()> {
                unreachable!()
            }
        }
        impl Volume for Disk {
            fn read_only(&self) -> bool {
                false
            }
            fn capacity(&self) -> u64 {
                8192
            }
            fn generation(&self) -> u64 {
                self.0 + 1
            }
            fn discard(&mut self, first: u64, blocks: u64) -> io::Result<()> {
                assert_eq!((first, blocks), (1, 1));
                self.0 += 1;
                Ok(())
            }
        }
        let card = [2, 0, 0, 0, 0, 1];
        let owner = [2, 0, 0, 0, 0, 2];
        let key = [7; 32];
        let serial = [9; 20];
        let mut block = Block::new(Grant::new(card, owner, 1, 1, 1, key).unwrap(), serial);
        let mut disk = Disk::default();
        let mut packet = [0; HEADER + TAG];
        packet[..6].copy_from_slice(&owner);
        packet[6..12].copy_from_slice(&card);
        packet[12..16].copy_from_slice(&[0x88, 0xb5, 1, 1]);
        packet[16..24].copy_from_slice(b"TIDEBLK1");
        for offset in [24, 32, 40, 96] {
            packet[offset] = 1;
        }
        packet[48] = 8;
        packet[56..60].copy_from_slice(&4096u32.to_le_bytes());
        packet[62] = DISCARD;
        packet[104..124].copy_from_slice(&serial);
        let tag = blake3::keyed_hash(&key, &packet[..HEADER]);
        packet[HEADER..].copy_from_slice(tag.as_bytes());
        let first = block.exchange(&mut disk, &packet).unwrap().unwrap();
        assert_eq!(first.operation, Some((DISCARD, 8, 4096)));
        assert_eq!(first.bytes.len(), packet.len());
        assert_eq!(first.bytes[63], 3);
        let answer = first.bytes.to_vec();
        let retry = block.exchange(&mut disk, &packet).unwrap().unwrap();
        assert!(retry.repeated);
        assert_eq!(retry.operation, None);
        assert_eq!(retry.bytes, answer);
        assert_eq!(disk.0, 1);
        assert!(block.drained());
    }
}
