// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io, wide, word, Cache, Frame, Grant, Response, HEADER, SECTOR, TAG};

#[derive(Default)]
struct Lane {
    id: u64,
    shape: u64,
    next: usize,
    fetching: bool,
    packet: Vec<u8>,
    cache: Cache,
}

pub struct Filesystem {
    grant: Grant,
    lanes: [Lane; 2],
    destroyed: bool,
    failed: bool,
}

impl Filesystem {
    pub fn new(grant: Grant) -> Self {
        Self {
            grant,
            lanes: Default::default(),
            destroyed: false,
            failed: false,
        }
    }
    pub fn finished(&self) -> bool {
        !self.failed && self.destroyed && self.lanes.iter().all(|l| !l.fetching && l.next == 0)
    }
    pub fn exchange(
        &mut self,
        bytes: &[u8],
        dispatch: impl FnOnce(&[u8], bool, usize) -> io::Result<Vec<u8>>,
    ) -> io::Result<Option<Response<'_>>> {
        if self.failed {
            return Err(io::Error::other("file session fenced"));
        }
        let Some(frame) = self.grant.admit(bytes) else {
            return Ok(None);
        };
        let body = frame.body;
        let priority = match &body[16..24] {
            b"TIDEHIP1" => true,
            b"TIDEFUS1" => false,
            _ => return Ok(None),
        };
        if wide(body, 96) != self.grant.generation
            || &body[104..110] != b"tidefs"
            || body[110..124] != [0; 14]
        {
            return Ok(None);
        }
        let lane = &mut self.lanes[usize::from(priority)];
        let repeated = lane.cache.hit(&frame);
        if !repeated {
            self.failed = true;
            // After DESTROY, only fetches of the final result may proceed.
            if self.destroyed && body[62] != 0 {
                return Err(io::Error::other("request after destroy"));
            }
            self.destroyed |= lane.accept(&self.grant, &frame, priority, dispatch)?;
            self.failed = false;
        }
        Ok(Some(Response {
            bytes: &lane.cache.answer,
            repeated,
            operation: None,
        }))
    }
}

impl Lane {
    fn accept(
        &mut self,
        grant: &Grant,
        frame: &Frame<'_>,
        priority: bool,
        dispatch: impl FnOnce(&[u8], bool, usize) -> io::Result<Vec<u8>>,
    ) -> io::Result<bool> {
        let body = frame.body;
        let id = wide(body, 40);
        let input = word(body, 48);
        let capacity = word(body, 52);
        let part = u16::from_le_bytes(body[60..62].try_into().unwrap()) as usize;
        let upload = body[62] == 1;
        let exact = if upload { input } else { self.packet.len() };
        let sectors = exact.div_ceil(SECTOR);
        if !(40..=135168).contains(&input)
            || (priority && capacity != 0)
            || (!priority && !(16..=135168).contains(&capacity))
            || body[62] > 1
            || body[63] != 0
            || body[124..128] != [0; 4]
            || body.len() != HEADER + usize::from(upload) * SECTOR
            || word(body, 56) != sectors * SECTOR
            || part >= sectors
            || part != self.next
            || upload == self.fetching
            || body[64..96] != if part == 0 { [0; TAG] } else { self.cache.tag }
        {
            return Err(io::Error::other("file packet framing"));
        }
        if upload && part == 0 {
            if id <= self.id {
                return Err(io::Error::other("old file operation"));
            }
            self.id = id;
            self.shape = wide(body, 48);
            self.packet.clear();
        } else if id != self.id || wide(body, 48) != self.shape {
            return Err(io::Error::other("mixed file operation"));
        }
        let terminal = part + 1 == sectors;
        let answer = self.cache.reply(frame, grant, upload && terminal);
        let mut destroyed = false;
        if upload {
            self.packet.extend_from_slice(&body[HEADER..]);
            if terminal {
                if self.packet[input..].iter().any(|b| *b != 0) {
                    return Err(io::Error::other("nonzero upload padding"));
                }
                let request = &self.packet[..input];
                let reply = dispatch(request, priority, capacity)?;
                if reply.len() > capacity || (!priority && reply.len() < 16) {
                    return Err(io::Error::other("file reply outside grant"));
                }
                destroyed = !priority && word(request, 4) == 38 && reply[4..8] == [0; 4];
                self.packet = reply;
                self.fetching = !priority;
                answer[124..].copy_from_slice(&(self.packet.len() as u32).to_le_bytes());
            }
        } else {
            answer.extend_from_slice(&self.packet[part * SECTOR..exact.min((part + 1) * SECTOR)]);
            answer.resize(HEADER + SECTOR, 0);
            if terminal {
                self.fetching = false;
            }
        }
        self.next = if terminal { 0 } else { part + 1 };
        self.cache.sign(grant);
        Ok(destroyed)
    }
}
