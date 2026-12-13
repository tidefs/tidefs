// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Reference owner of one exclusive attachment. Test session material only.
use std::io;
use tidefs_guest_ring::{Reply, Request};
use tidefs_guest_volume::{stable_request, StableIo};
use tidefs_local_member::AttachedVolume;

const KEY: [u8; 32] = [0x73; 32];
const HEADER: usize = 128;
const TAG: usize = 32;
const SECTOR: usize = 512;
const ETH: &[u8] = &[2, 0, 0, 0, 0, 2, 2, 0, 0, 0, 0, 1, 0x88, 0xb5, 1, 1];

// Keep the generation returned by the real operation, not a simulator tick
// or a second disk operation that could make a missing flush look stable.
pub(super) trait Volume: StableIo {
    fn capacity(&self) -> u64;
    fn generation(&self) -> u64;
}

pub(super) struct Member<'a> {
    pub volume: &'a mut AttachedVolume,
    pub generation: u64,
}
impl Volume for Member<'_> {
    fn capacity(&self) -> u64 {
        self.volume.capacity()
    }
    fn generation(&self) -> u64 {
        self.generation
    }
}
impl StableIo for Member<'_> {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        self.volume.read(at, len).map_err(io::Error::other)
    }
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        let stamp = self.volume.write(at, data).map_err(io::Error::other)?;
        self.generation = stamp.generation.get();
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        let stamp = self.volume.flush().map_err(io::Error::other)?;
        self.generation = stamp.generation.get();
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Peer {
    session: u64,
    id: u64,
    next: usize,
    operation: [u8; 12],
    flags: [u8; 2],
    previous: [u8; TAG],
    data: Vec<u8>,
    reply: Vec<u8>,
    generation: u64,
    pub executed: Vec<(u8, u64, usize)>,
    pub duplicates: usize,
}

impl Peer {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(feature = "named-pool")]
    pub fn drained(&self) -> bool {
        self.next == 0
    }

    pub fn bind(&mut self, session: u64, generation: u64) {
        assert!(session > self.session && generation >= self.generation);
        self.session = session;
        self.generation = generation;
        self.id = 0;
        self.next = 0;
        self.reply.clear();
        self.data.clear();
    }

    pub fn exchange(
        &mut self,
        disk: &mut impl Volume,
        serial: [u8; 20],
        packet: &[u8],
    ) -> Result<&[u8], &'static str> {
        if !matches!(packet.len(), 160 | 672) {
            return Err("invalid MAC frame length");
        }
        let (body, tag) = packet.split_at(packet.len() - TAG);
        if blake3::keyed_hash(&KEY, body) != *tag {
            return Err("card emitted an unauthenticated frame");
        }
        let value = |i| u64::from_le_bytes(body[i..i + 8].try_into().unwrap());
        if &body[..16] != ETH
            || &body[16..24] != b"TIDEBLK1"
            || value(24) != self.session
            || value(32) != 0x42
            || body[104..124] != serial
            || body[124..128] != [0; 4]
        {
            return Err("wrong storage binding");
        }
        let id = value(40);
        if id == self.id && !self.reply.is_empty() && tag == self.previous {
            self.duplicates += 1;
            return Ok(&self.reply);
        }
        let sector = value(48);
        let length = u32::from_le_bytes(body[56..60].try_into().unwrap()) as usize;
        let part = u16::from_le_bytes(body[60..62].try_into().unwrap()) as usize;
        let op = body[62];
        let flush = body[63] == 4;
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
            _ => false,
        };
        if !valid
            || !matches!(body[63], 0 | 4)
            || value(96) != self.generation
            || body.len() != HEADER + if op == 1 { SECTOR } else { 0 }
        {
            return Err("wrong operation or version");
        }
        if part == 0 {
            if self.next != 0 || id <= self.id || body[64..96] != [0; TAG] {
                return Err("stale or overlapping operation");
            }
            self.id = id;
            self.operation.copy_from_slice(&body[48..60]);
            self.flags.copy_from_slice(&body[62..64]);
            self.data.clear();
        } else if part != self.next
            || id != self.id
            || body[48..60] != self.operation
            || body[62..64] != self.flags
            || body[64..96] != self.previous
        {
            return Err("broken sector sequence");
        }
        if op == 1 {
            self.data.extend_from_slice(&body[HEADER..]);
        }
        let terminal = part + 1 >= count;
        if (op == 0 && part == 0) || (op != 0 && terminal) {
            let request = Request {
                kind: if op == 2 { 4 } else { op as u32 },
                sector,
                input: std::mem::take(&mut self.data),
                output_len: if op == 0 { length } else { 0 },
            };
            let capacity = disk.capacity();
            let Reply::Ok(data) = stable_request(request, capacity, serial, flush, disk) else {
                return Err("member operation failed");
            };
            self.executed.push((op, sector, length));
            self.generation = disk.generation();
            self.data = data;
        }
        self.next = if terminal { 0 } else { part + 1 };
        self.previous.copy_from_slice(tag);
        self.reply.clear();
        self.reply.extend_from_slice(&body[..HEADER]);
        self.reply[..6].copy_from_slice(&ETH[6..12]);
        self.reply[6..12].copy_from_slice(&ETH[..6]);
        self.reply[15] = 2;
        self.reply[63] |= if terminal && op != 0 { 3 } else { 1 };
        self.reply[64..96].copy_from_slice(tag);
        self.reply[96..104].copy_from_slice(&self.generation.to_le_bytes());
        if op == 0 {
            self.reply
                .extend_from_slice(&self.data[part * SECTOR..(part + 1) * SECTOR]);
        }
        let digest = blake3::keyed_hash(&KEY, &self.reply);
        self.reply.extend_from_slice(digest.as_bytes());
        Ok(&self.reply)
    }
}

// Generate a correctly authenticated but semantically invalid candidate.
// This must not change the cached response for a legitimate retry.
pub(super) fn alter(packet: &mut [u8], fault: &str) {
    match fault {
        "short" => packet[56..60].copy_from_slice(&511u32.to_le_bytes()),
        "unstable" => packet[63] &= !2,
        "wrong-tag" => packet[64] ^= 1,
        "rollback" => packet[96..104].fill(0),
        "binding" => packet[32] ^= 1,
        "index" => packet[60] ^= 1,
        "valid" => return,
        _ => panic!("unknown response cut"),
    }
    let (body, tag) = packet.split_at_mut(packet.len() - TAG);
    tag.copy_from_slice(blake3::keyed_hash(&KEY, body).as_bytes());
}
