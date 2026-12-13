// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Replay peer. Session material and the fault cuts are local to the test.

use tidefs_card_peer::{Filesystem, Grant};
const KEY: [u8; 32] = [0x64; 32];

#[derive(Default)]
pub(super) struct Peer {
    file: Option<Filesystem>,
    session: u64,
    generation: u64,
    pub writes: usize,
    pub committed: u64,
    pub syncs: usize,
    pub dir_syncs: usize,
    pub syncfs: usize,
    pub forgets: usize,
    pub repeats: usize,
}

impl Peer {
    pub fn bind(&mut self, session: u64, generation: u64) {
        assert!(session > self.session && generation >= self.generation);
        self.session = session;
        self.generation = generation;
        let grant = Grant::new(
            [2, 0, 0, 0, 0, 3],
            [2, 0, 0, 0, 0, 4],
            0x43,
            session,
            generation,
            KEY,
        )
        .unwrap();
        self.file = Some(Filesystem::new(grant));
    }
    pub fn exchange(
        &mut self,
        frame: &[u8],
        cut: &str,
        dispatch: impl FnOnce(&[u8], bool, usize) -> Result<Vec<u8>, Box<dyn std::error::Error>>,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let reply = self
            .file
            .as_mut()
            .unwrap()
            .exchange(frame, |packet, priority, capacity| {
                let opcode = u32::from_le_bytes(packet[4..8].try_into().unwrap());
                let reply = dispatch(packet, priority, capacity)
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                self.writes += usize::from(opcode == 16);
                if !priority && reply.len() >= 16 && reply[4..8] == [0; 4] {
                    self.committed += u64::from(opcode == 16);
                    self.syncs += usize::from(opcode == 20);
                    self.dir_syncs += usize::from(opcode == 30);
                    self.syncfs += usize::from(opcode == 50);
                }
                self.forgets += usize::from(priority);
                Ok(reply)
            })?
            .ok_or("file request outside grant")?;
        self.repeats += usize::from(reply.repeated);
        let mut result = reply.bytes.to_vec();
        let upload = frame[62] == 1;
        let body_len = result.len() - 32;
        let (answer, tag) = result.split_at_mut(body_len);
        match cut {
            "valid" => return Ok(result),
            "wrong-id" if !upload && answer.len() >= 144 => answer[136] ^= 1,
            "bad-error" if !upload && answer.len() >= 144 => {
                answer[132..136].copy_from_slice(&(-512i32).to_le_bytes())
            }
            "too-large" if upload => answer[124..].copy_from_slice(&0x40010u32.to_le_bytes()),
            _ => return Err("unknown file fault".into()),
        }
        let digest = blake3::keyed_hash(&KEY, answer);
        tag.copy_from_slice(digest.as_bytes());
        Ok(result)
    }
}
