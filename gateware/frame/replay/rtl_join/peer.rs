// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Reference owner of one exclusive attachment. Test session material only.
use std::io;
pub(super) use tidefs_card_peer::Volume;
use tidefs_card_peer::{Block, Grant};
use tidefs_guest_volume::StableIo;
use tidefs_local_member::AttachedVolume;

const KEY: [u8; 32] = [0x73; 32];
const TAG: usize = 32;

pub(super) struct Member<'a> {
    pub volume: &'a mut AttachedVolume,
    pub generation: u64,
}
impl Volume for Member<'_> {
    fn read_only(&self) -> bool {
        false
    }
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
    block: Option<Block>,
    session: u64,
    pub executed: Vec<(u8, u64, usize)>,
    pub duplicates: usize,
}
impl Peer {
    pub fn generation(&self) -> u64 {
        self.block.as_ref().map_or(0, Block::generation)
    }
    pub fn bind(&mut self, session: u64, generation: u64, serial: [u8; 20]) {
        assert!(session > self.session && generation >= self.generation());
        self.session = session;
        let grant = Grant::new(
            [2, 0, 0, 0, 0, 1],
            [2, 0, 0, 0, 0, 2],
            0x42,
            session,
            generation,
            KEY,
        )
        .unwrap();
        self.block = Some(Block::new(grant, serial));
    }
    pub fn exchange(&mut self, volume: &mut impl Volume, bytes: &[u8]) -> io::Result<&[u8]> {
        let reply = self
            .block
            .as_mut()
            .unwrap()
            .exchange(volume, bytes)?
            .ok_or_else(|| io::Error::other("block request outside grant"))?;
        self.executed.extend(reply.operation);
        self.duplicates += usize::from(reply.repeated);
        Ok(reply.bytes)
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
