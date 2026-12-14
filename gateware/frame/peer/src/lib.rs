// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One private Ethernet attachment per admitted local storage owner.
//! No guest memory, key distribution or Pool selection on the wire.
#![forbid(unsafe_code)]

mod block;
mod file;
#[cfg(target_os = "linux")]
pub mod link;
#[cfg(all(target_os = "linux", feature = "named-pool"))]
pub mod named;
pub use block::{Block, Volume, DISCARD, WRITE_ZEROES};
pub use file::Filesystem;
use std::io;

const HEADER: usize = 128;
const TAG: usize = 32;
const SECTOR: usize = 512;
const SHORT: usize = HEADER + TAG;
pub const MAX_FRAME: usize = SHORT + SECTOR;

/// The manager installs the same address pair and grant on the card. Never
/// reissue a session after a peer restart, even if the root hasn't changed.
pub struct Grant {
    card: [u8; 6],
    owner: [u8; 6],
    attachment: u64,
    session: u64,
    generation: u64,
    key: [u8; 32],
}

impl Grant {
    pub fn new(
        card: [u8; 6],
        owner: [u8; 6],
        attachment: u64,
        session: u64,
        generation: u64,
        key: [u8; 32],
    ) -> io::Result<Self> {
        if card == owner
            || [card, owner].iter().any(|a| *a == [0; 6] || a[0] & 1 != 0)
            || attachment == 0
            || session == 0
            || generation == 0
            || key == [0; 32]
        {
            return Err(io::Error::other("invalid card attachment"));
        }
        Ok(Self {
            card,
            owner,
            attachment,
            session,
            generation,
            key,
        })
    }

    // Ignore traffic outside this grant, including delayed frames from a
    // retired card. Never consult the retry cache before authentication.
    fn admit<'a>(&self, bytes: &'a [u8]) -> Option<Frame<'a>> {
        if !matches!(bytes.len(), SHORT | MAX_FRAME)
            || bytes[..6] != self.owner
            || bytes[6..12] != self.card
            || bytes[12..16] != [0x88, 0xb5, 1, 1]
            || wide(bytes, 24) != self.session
            || wide(bytes, 32) != self.attachment
        {
            return None;
        }
        let (body, tag) = bytes.split_at(bytes.len() - TAG);
        if blake3::keyed_hash(&self.key, body) != *tag {
            return None;
        }
        Some(Frame {
            body,
            tag: tag.try_into().unwrap(),
        })
    }
}

fn wide(body: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(body[at..at + 8].try_into().unwrap())
}
fn word(body: &[u8], at: usize) -> usize {
    u32::from_le_bytes(body[at..at + 4].try_into().unwrap()) as usize
}
struct Frame<'a> {
    body: &'a [u8],
    tag: &'a [u8; TAG],
}

#[derive(Default)]
struct Cache {
    tag: [u8; TAG],
    answer: Vec<u8>,
}

impl Cache {
    fn hit(&self, frame: &Frame<'_>) -> bool {
        !self.answer.is_empty() && *frame.tag == self.tag
    }
    fn reply(&mut self, frame: &Frame<'_>, grant: &Grant, stable: bool) -> &mut Vec<u8> {
        self.tag = *frame.tag;
        self.answer.clear();
        self.answer.extend_from_slice(&frame.body[..HEADER]);
        self.answer[..6].copy_from_slice(&grant.card);
        self.answer[6..12].copy_from_slice(&grant.owner);
        self.answer[15] = 2;
        self.answer[63] |= if stable { 3 } else { 1 };
        self.answer[64..96].copy_from_slice(frame.tag);
        self.answer[96..104].copy_from_slice(&grant.generation.to_le_bytes());
        &mut self.answer
    }
    fn sign(&mut self, grant: &Grant) {
        let digest = blake3::keyed_hash(&grant.key, &self.answer);
        self.answer.extend_from_slice(digest.as_bytes());
    }
}

/// A borrowed response never outlives its retry cache. A caller may lose
/// the transmission, but may not turn a retry into another storage call.
pub struct Response<'a> {
    pub bytes: &'a [u8],
    pub repeated: bool,
    /// A newly executed block operation, not a sector acknowledgment.
    pub operation: Option<(u8, u64, usize)>,
}
