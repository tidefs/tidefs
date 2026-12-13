// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Replay peer. Session material and the fault cuts are local to the test.

const ETH: &[u8] = &[2, 0, 0, 0, 0, 4, 2, 0, 0, 0, 0, 3, 0x88, 0xb5, 1, 1];
const KEY: [u8; 32] = [0x64; 32];
const SECTOR: usize = 512;

#[derive(Default)]
struct Lane {
    id: u64,
    shape: u64,
    next: usize,
    fetching: bool,
    packet: Vec<u8>,
    tag: [u8; 32],
    answer: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Peer {
    session: u64,
    generation: u64,
    lanes: [Lane; 2],
    pub writes: usize,
    pub committed: u64,
    pub syncs: usize,
    pub dir_syncs: usize,
    pub syncfs: usize,
    pub destroyed: bool,
    pub forgets: usize,
    pub repeats: usize,
}

impl Peer {
    #[cfg(feature = "named-pool")]
    pub fn finished(&self) -> bool {
        self.destroyed && self.lanes.iter().all(|l| !l.fetching && l.next == 0)
    }

    pub fn bind(&mut self, session: u64, generation: u64) {
        assert!(session > self.session && generation >= self.generation);
        self.session = session;
        self.generation = generation;
        self.lanes = Default::default();
        self.destroyed = false;
    }

    pub fn exchange(
        &mut self,
        frame: &[u8],
        cut: &str,
        dispatch: impl FnOnce(&[u8], bool, usize) -> Result<Vec<u8>, Box<dyn std::error::Error>>,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        if !matches!(frame.len(), 160 | 672) {
            return Err("file frame length".into());
        }
        let (body, tag) = frame.split_at(frame.len() - 32);
        if blake3::keyed_hash(&KEY, body) != *tag {
            return Err("file tag".into());
        }
        let wide = |i| u64::from_le_bytes(body[i..i + 8].try_into().unwrap());
        let word = |i| u32::from_le_bytes(body[i..i + 4].try_into().unwrap()) as usize;
        let priority = match &body[16..24] {
            b"TIDEHIP1" => true,
            b"TIDEFUS1" => false,
            _ => return Err("file domain".into()),
        };
        if &body[..16] != ETH
            || wide(24) != self.session
            || wide(32) != 0x43
            || wide(96) != self.generation
            || &body[104..110] != b"tidefs"
            || body[110..128] != [0; 18]
            || body[63] != 0
        {
            return Err("file attachment".into());
        }
        let lane = &mut self.lanes[usize::from(priority)];
        if !lane.answer.is_empty() && tag == lane.tag {
            self.repeats += 1;
            return Ok(lane.answer.clone());
        }
        let id = wide(40);
        let input = word(48);
        let capacity = word(52);
        let part = u16::from_le_bytes(body[60..62].try_into()?) as usize;
        let upload = body[62] == 1;
        let exact = if upload { input } else { lane.packet.len() };
        let sectors = exact.div_ceil(SECTOR);
        if !(40..=135168).contains(&input)
            || (priority && capacity != 0)
            || (!priority && !(16..=135168).contains(&capacity))
            || body[62] > 1
            || body.len() != 128 + usize::from(upload) * SECTOR
            || word(56) != sectors * SECTOR
            || part >= sectors
            || part != lane.next
            || upload == lane.fetching
            || body[64..96] != if part == 0 { [0; 32] } else { lane.tag }
        {
            return Err("file packet framing".into());
        }
        if upload && part == 0 {
            if id <= lane.id {
                return Err("old file operation".into());
            }
            lane.id = id;
            lane.shape = wide(48);
            lane.packet.clear();
        } else if id != lane.id || wide(48) != lane.shape {
            return Err("mixed file operation".into());
        }
        let terminal = part + 1 == sectors;
        let mut answer = body[..128].to_vec();
        answer[..6].copy_from_slice(&ETH[6..12]);
        answer[6..12].copy_from_slice(&ETH[..6]);
        answer[15] = 2;
        answer[63] = if upload && terminal { 3 } else { 1 };
        answer[64..96].copy_from_slice(tag);
        if upload {
            lane.packet.extend_from_slice(&body[128..]);
            if terminal {
                if lane.packet[input..].iter().any(|b| *b != 0) {
                    return Err("nonzero upload padding".into());
                }
                let opcode = u32::from_le_bytes(lane.packet[4..8].try_into()?);
                let reply = dispatch(&lane.packet[..input], priority, capacity)?;
                if reply.len() > capacity || (!priority && reply.len() < 16) {
                    return Err("file reply outside grant".into());
                }
                self.writes += usize::from(opcode == 16);
                if !priority && reply[4..8] == [0; 4] {
                    self.committed += u64::from(opcode == 16);
                    self.syncs += usize::from(opcode == 20);
                    self.dir_syncs += usize::from(opcode == 30);
                    self.syncfs += usize::from(opcode == 50);
                    self.destroyed |= opcode == 38;
                }
                self.forgets += usize::from(priority);
                lane.packet = reply;
                lane.fetching = !priority;
                answer[124..].copy_from_slice(&(lane.packet.len() as u32).to_le_bytes());
            }
        } else {
            answer.extend_from_slice(&lane.packet[part * SECTOR..exact.min((part + 1) * SECTOR)]);
            answer.resize(128 + SECTOR, 0);
            if terminal {
                lane.fetching = false;
            }
        }
        lane.next = if terminal { 0 } else { part + 1 };
        lane.tag.copy_from_slice(tag);
        match cut {
            "valid" => (),
            "wrong-id" if !upload => answer[136] ^= 1,
            "bad-error" if !upload => answer[132..136].copy_from_slice(&(-512i32).to_le_bytes()),
            "too-large" if upload && terminal => {
                answer[124..].copy_from_slice(&0x40010u32.to_le_bytes())
            }
            _ => return Err("unknown file fault".into()),
        }
        let digest = blake3::keyed_hash(&KEY, &answer);
        answer.extend_from_slice(digest.as_bytes());
        lane.answer = answer.clone();
        Ok(answer)
    }
}
