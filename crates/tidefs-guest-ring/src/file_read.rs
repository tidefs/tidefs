// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::num::NonZeroU64;

pub(super) struct Read {
    fh: u64,
    offset: u64,
    pub(super) size: u32,
    read_flags: u32,
    flags: u32,
}
impl Read {
    pub(super) fn decode(raw: &[u8; 40]) -> Self {
        let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
        let wide = |i: usize| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
        Self {
            fh: wide(0),
            offset: wide(8),
            size: word(16),
            // LOCKOWNER marks the opaque word at 24 as valid. This export
            // grants no locks and does not use it as an identity.
            read_flags: word(20),
            flags: word(32),
        }
    }
    pub(super) fn fetch(
        &self,
        view: &mut impl FileNamespace,
        handles: &file_handles::Handles,
        persona: Persona,
        request_owner: (u32, u32),
        node: u64,
    ) -> std::result::Result<Vec<u8>, i32> {
        let Self {
            fh,
            offset,
            size,
            read_flags,
            flags,
        } = *self;
        let owner = persona.owner;
        let mode = handles.mode(node, fh);
        let supplied = flags & 3;
        let flags = if mode == Some(2) && supplied == 2 {
            handles
                .abi
                .normalize(flags & !3, persona.grant.permits(Grant::WRITE))
        } else {
            handles.abi.normalize(flags, false)
        };
        let held = matches!(mode,Some(m @ (0|2)) if m==supplied);
        let refused: Option<i32> = include!("read-gate.inc");
        if let Some(errno) = refused {
            return Err(errno);
        }
        let id = NonZeroU64::new(node).ok_or(9)?;
        // Storage returns the verified range or an error, never a partial
        // frame. The wire reply independently enforces descriptor capacity.
        view.read(id, offset, size).map_err(|_| 5)
    }
}
