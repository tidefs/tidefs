// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

// No ledger parameter: attributes are an observation, not an entry grant.
pub(super) fn observe(
    view: &mut AttachedNamespace,
    persona: Persona,
    request_owner: (u32, u32),
    node: u64,
    flags: u32,
) -> std::result::Result<[u8; 104], i32> {
    let owner = persona.owner;
    let refused: Option<i32> = include!("attr-gate.inc");
    if let Some(errno) = refused.or_else(|| view.check_root().err().map(|_| 5)) {
        Err(errno)
    } else {
        Ok(file_attr::out(
            node,
            tidefs_types_vfs_core::PosixAttrs::canonical_root(
                owner,
                matches!(persona.grant, Grant::Rename | Grant::Unlink | Grant::Link),
            ),
        ))
    }
}
