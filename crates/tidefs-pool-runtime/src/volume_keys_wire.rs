// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Ordinary immutable volume object names, before Store name-key derivation.

fn with_name<T, const N: usize>(parts: [&[u8]; N], key: impl FnOnce(&[u8]) -> T) -> T {
    // The longest name is the v2 chunk: prefix, id, leaf, generation,
    // packing ordinal, and digest. No allocator or heap is needed.
    let mut name = [0; 96];
    let mut n = 0;
    for part in parts {
        name[n..n + part.len()].copy_from_slice(part);
        n += part.len();
    }
    key(&name[..n])
}

pub(crate) fn semantic<T>(
    id: &[u8; 16],
    kind: u8,
    generation: u64,
    digest: &[u8; 32],
    key: impl FnOnce(&[u8]) -> T,
) -> T {
    with_name(
        [
            b"tidefs:semantic-root:v1\0",
            id,
            &[kind],
            &generation.to_le_bytes(),
            digest,
        ],
        key,
    )
}

pub(crate) fn chunk<T>(
    id: &[u8; 16],
    leaf: u64,
    generation: u64,
    part: u16,
    digest: &[u8; 32],
    key: impl FnOnce(&[u8]) -> T,
) -> T {
    let (prefix, width): (&[u8], _) = if part == 0 {
        (b"tidefs:volume-chunk:v1\0", 0)
    } else {
        (b"tidefs:volume-chunk:v2\0", 2)
    };
    with_name(
        [
            prefix,
            id,
            &leaf.to_le_bytes(),
            &generation.to_le_bytes(),
            &part.to_le_bytes()[..width],
            digest,
        ],
        key,
    )
}

pub(crate) fn leaf<T>(id: &[u8; 16], digest: &[u8; 32], key: impl FnOnce(&[u8]) -> T) -> T {
    with_name([b"tidefs:volume-spans:v1\0", id, digest], key)
}

pub(crate) fn node<T>(
    id: &[u8; 16],
    level: u8,
    digest: &[u8; 32],
    key: impl FnOnce(&[u8]) -> T,
) -> T {
    with_name([b"tidefs:volume-map-node:v1\0", id, &[level], digest], key)
}
