// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io, wide, word, Cache, Frame, Grant, Response, HEADER, SECTOR, TAG};
use tidefs_guest_ring::{Reply, Request};
use tidefs_guest_volume::{stable_request, StableIo};

/// Exclusive pin. `write_at` includes publication, even without FLUSH.
pub trait Volume: StableIo {
    fn capacity(&self) -> u64;
    fn generation(&self) -> u64;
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
        let terminal = part + 1 >= count;
        let mut operation = None;
        if (op == 0 && part == 0) || (op != 0 && terminal) {
            let request = Request {
                kind: if op == 2 { 4 } else { op as u32 },
                sector,
                input: std::mem::take(&mut self.data),
                output_len: if op == 0 { length } else { 0 },
            };
            let Reply::Ok(data) =
                stable_request(request, disk.capacity(), self.serial, flush, disk)
            else {
                return Err(io::Error::other("volume operation failed"));
            };
            if disk.generation() < self.grant.generation
                || (op == 0 && disk.generation() != self.grant.generation)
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
