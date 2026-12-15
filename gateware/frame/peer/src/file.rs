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
    remount: bool,
    failed: bool,
}

impl Filesystem {
    pub fn new(grant: Grant) -> Self {
        Self {
            grant,
            lanes: Default::default(),
            destroyed: false,
            remount: false,
            failed: false,
        }
    }
    /// Allow a fresh ordinary INIT after DESTROY and both reply lanes drain.
    /// The dispatcher must validate the new mount on the same grant.
    pub fn remountable(grant: Grant) -> Self {
        Self {
            remount: true,
            ..Self::new(grant)
        }
    }
    fn drained(&self) -> bool {
        self.lanes.iter().all(|l| !l.fetching && l.next == 0)
    }
    /// Check only after a trusted retirement. The first accepted upload
    /// consumes an operation ID, even if it never reaches FUSE dispatch.
    pub fn ready_for_handback(&self) -> bool {
        self.quiesced() && (self.destroyed || self.lanes.iter().all(|l| l.id == 0))
    }
    /// This does not certify FUSE unmount or the canonical edit outcome.
    pub fn quiesced(&self) -> bool {
        !self.failed && self.drained()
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
        let index = usize::from(priority);
        let repeated = self.lanes[index].cache.hit(&frame);
        if !repeated {
            let upload = body[62] != 0;
            let begin_mount = self.destroyed && upload;
            let drained = !begin_mount || self.drained();
            self.failed = true;
            if begin_mount {
                // The old reply and both lanes must have drained. Retain
                // their transport IDs and replay floors across a new INIT.
                let init = body.get(HEADER + 4..HEADER + 8)
                    .is_some_and(|code| code == 26u32.to_le_bytes());
                if !self.remount || !drained || priority || !init {
                    return Err(io::Error::other("request after destroy"));
                }
                self.destroyed = false;
            }
            self.destroyed |= self.lanes[index].accept(&self.grant, &frame, priority, dispatch)?;
            self.failed = false;
        }
        Ok(Some(Response {
            bytes: &self.lanes[index].cache.answer,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_first_fragment_is_not_unused() {
        let grant = Grant::new([2, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0, 2], 1, 1, 1, [7; 32])
            .unwrap();
        let mut frame = [0; HEADER + SECTOR + TAG];
        frame[..6].copy_from_slice(&grant.owner);
        frame[6..12].copy_from_slice(&grant.card);
        frame[12..16].copy_from_slice(&[0x88, 0xb5, 1, 1]);
        frame[16..24].copy_from_slice(b"TIDEFUS1");
        for offset in [24, 32, 40, 96] {
            frame[offset] = 1;
        }
        frame[48..52].copy_from_slice(&513u32.to_le_bytes());
        frame[52..56].copy_from_slice(&16u32.to_le_bytes());
        frame[56..60].copy_from_slice(&1024u32.to_le_bytes());
        frame[62] = 1;
        frame[104..110].copy_from_slice(b"tidefs");
        let tag = blake3::keyed_hash(&grant.key, &frame[..HEADER + SECTOR]);
        let mut file = Filesystem::remountable(grant);
        assert!(file.ready_for_handback());
        assert!(file.exchange(&frame, |_, _, _| unreachable!()).unwrap().is_none());
        assert!(file.ready_for_handback());

        frame[HEADER + SECTOR..].copy_from_slice(tag.as_bytes());
        let reply = file.exchange(&frame, |_, _, _| unreachable!()).unwrap().unwrap();
        assert!(!reply.repeated);
        assert!(!file.ready_for_handback());
    }
}
