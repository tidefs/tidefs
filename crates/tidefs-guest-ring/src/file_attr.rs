// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::num::NonZeroU64;

use tidefs_types_vfs_core::PosixAttrs;

fn encode(node: u64, fields: PosixAttrs) -> [u8; 88] {
    include!("file-stat-attr.inc")
}

pub(super) fn entry(id: u64, size: u32, links: u32, persona: Persona) -> [u8; 128] {
    // No node reuse on these exports. Both cache TTLs are zero.
    let mut outbuf = [0; 128];
    outbuf[..8].copy_from_slice(&id.to_le_bytes());
    outbuf[8..16].copy_from_slice(&1u64.to_le_bytes());
    let attr = encode(
        id,
        PosixAttrs::canonical_file(persona.owner, persona.grant.writable_open(), size, links),
    );
    include!("file-stat-entry.inc");
    outbuf
}

pub(super) fn observe(
    view: &mut impl FileNamespace,
    persona: Persona,
    request_owner: (u32, u32),
    node: u64,
    (flags, fh): (u32, u64),
    credits: &lookup::Ledger,
    handles: &file_handles::Handles,
) -> std::result::Result<[u8; 104], i32> {
    // Interpret fh only for GETATTR_FH. Neither lookup nor open grants credentials.
    let owner = persona.owner;
    let refs = credits.count(node);
    let error: Option<i32> = include!("handle-stat-gate.inc");
    if let Some(errno) = error {
        return Err(errno);
    }
    let id = NonZeroU64::new(node).ok_or(116)?;
    observed_file(view, persona, id)
}
/// Encode reauthenticated metadata, not the size requested by the caller.
pub(super) fn observed_file(
    view: &mut impl FileNamespace,
    persona: Persona,
    id: NonZeroU64,
) -> std::result::Result<[u8; 104], i32> {
    let node = id.get();
    let (size, links) = view.info(id).map_err(|_| 5)?;
    Ok(out(
        node,
        PosixAttrs::canonical_file(persona.owner, persona.grant.writable_open(), size, links),
    ))
}

pub(super) fn out(node: u64, fields: PosixAttrs) -> [u8; 104] {
    let attr = encode(node, fields);
    let mut outbuf = [0; 104];
    include!("file-stat-out.inc");
    outbuf
}
