// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Prepared immutable graph of a single aligned overwrite. No persistent I/O.
use super::{
    blake3, dirty,
    ordinary_object::Objects,
    ordinary_volume::Usage,
    record_wire::name_key,
    volume_keys_wire as keys,
    volume_map_wire::{self as map, Leaf, Node, Reference, Span},
    volume_root_wire::{map_level, Volume, BLOCK, LEAF_BLOCKS},
};
use crate::ordinary::publish::{NewObject, ObjectRef};
use kernel::{error::code, prelude::*};

pub(super) struct Edit {
    pub(super) objects: KVVec<NewObject>,
    pub(super) volume: Volume,
    pub(super) usage: Usage,
}

fn remember(
    objects: &mut KVVec<NewObject>,
    bytes: KVVec<u8>,
    key: impl FnOnce(&[u8; 32]) -> [u8; 32],
) -> Result<Reference> {
    let digest = *blake3::hash(bytes.as_slice()).as_bytes();
    let reference = Reference {
        key: key(&digest),
        digest,
    };
    objects.push(
        NewObject {
            reference: ObjectRef {
                key: reference.key,
                digest,
            },
            bytes,
        },
        GFP_KERNEL,
    )?;
    Ok(reference)
}

fn load(objects: &Objects<'_>, reference: Reference, max: u64) -> Result<KVVec<u8>> {
    objects
        .locate(reference.key, reference.digest, false)?
        .read(objects.member, max as usize)
}

#[inline(never)]
fn edit_leaf(
    objects: &Objects<'_>,
    old: Option<Reference>,
    start: u16,
    edit: Reference,
    usage: &mut Usage,
) -> Result<KVVec<u8>> {
    let mut spans = KVVec::new();
    let replacement = Span {
        start,
        count: 1,
        offset: 0,
        object_blocks: 1,
        pack_page: None,
        reference: edit,
    };
    let mut placed = false;
    if let Some(old) = old {
        let bytes = load(objects, old, map::leaf_len(u64::from(LEAF_BLOCKS)))?;
        let leaf = Leaf::decode(bytes.as_slice()).map_err(|_| dirty())?;
        usage.bytes = usage.bytes.checked_sub(bytes.len()).ok_or_else(dirty)?;
        for span in leaf.spans() {
            usage.extents = usage.extents.checked_sub(1).ok_or_else(dirty)?;
            usage.bytes = usage
                .bytes
                .checked_sub(usize::from(span.object_blocks) * BLOCK as usize)
                .ok_or_else(dirty)?;
            if span.end() <= start {
                spans.push(span, GFP_KERNEL)?;
                continue;
            }
            if !placed {
                if span.start < start {
                    spans.push(span.slice(span.start, start), GFP_KERNEL)?;
                }
                spans.push(replacement, GFP_KERNEL)?;
                placed = true;
            }
            if span.start > start {
                spans.push(span, GFP_KERNEL)?;
            } else if span.end() > start + 1 {
                spans.push(span.slice(start + 1, span.end()), GFP_KERNEL)?;
            }
        }
    } else {
        usage.visits += 1;
    }
    if !placed {
        spans.push(replacement, GFP_KERNEL)?;
    }
    let mut out = KVVec::from_elem(0, map::leaf_len(spans.len() as u64) as usize, GFP_KERNEL)?;
    map::encode_leaf(out.as_mut_slice(), spans.iter().copied()).ok_or_else(dirty)?;
    usage.extents += spans.len();
    usage.bytes += out.len()
        + spans
            .iter()
            .map(|span| usize::from(span.object_blocks) * BLOCK as usize)
            .sum::<usize>();
    Ok(out)
}

#[inline(never)]
fn edit_node(
    objects: &Objects<'_>,
    old: Option<Reference>,
    digit: u8,
    level: u8,
    edit: Reference,
    usage: &mut Usage,
) -> Result<KVVec<u8>> {
    let mut children = KVVec::from_elem(None, 256, GFP_KERNEL)?;
    if let Some(old) = old {
        let bytes = load(objects, old, map::map_len(256))?;
        let node = Node::decode(bytes.as_slice()).map_err(|_| dirty())?;
        if node.level != level {
            return Err(dirty());
        }
        usage.bytes = usage.bytes.checked_sub(bytes.len()).ok_or_else(dirty)?;
        for (index, child) in node.children() {
            children[usize::from(index)] = Some(child);
        }
    } else {
        usage.visits += 1;
    }
    children[usize::from(digit)] = Some(edit);
    let mut rows = KVVec::new();
    for (index, child) in children.iter().enumerate() {
        if let Some(child) = child {
            rows.push((index as u8, *child), GFP_KERNEL)?;
        }
    }
    let mut bytes = KVVec::from_elem(0, map::map_len(rows.len() as u64) as usize, GFP_KERNEL)?;
    map::encode_node(bytes.as_mut_slice(), level, rows.iter().copied()).ok_or_else(dirty)?;
    usage.bytes += bytes.len();
    Ok(bytes)
}

/// In birth order: chunk, leaf, changed ancestors, then the volume root.
/// No generation or name is minted if geometry or the predecessor disagree.
#[inline(never)]
pub(super) fn overwrite(
    objects: &Objects<'_>,
    volume: &Volume,
    id: [u8; 16],
    byte: u64,
    data: &[u8; BLOCK as usize],
    mut usage: Usage,
) -> Result<Edit> {
    let block = u64::from(BLOCK);
    if byte % block != 0
        || byte
            .checked_add(block)
            .is_none_or(|end| end > volume.capacity)
    {
        return Err(code::EINVAL);
    }
    let generation = volume.generation.checked_add(1).ok_or(code::EOVERFLOW)?;
    let n = byte / block;
    let leaf_index = n / u64::from(LEAF_BLOCKS);
    let part = (n % u64::from(LEAF_BLOCKS)) as u16;
    let depth = usize::from(map_level(volume.capacity));
    let mut parents = [None; map::MAX_LEVEL as usize + 1];
    let mut next = volume.map.map(|(key, digest)| Reference { key, digest });
    for level in (0..=depth).rev() {
        parents[level] = next;
        if let Some(reference) = next {
            let bytes = load(objects, reference, map::map_len(256))?;
            let node = Node::decode(bytes.as_slice()).map_err(|_| dirty())?;
            if usize::from(node.level) != level {
                return Err(dirty());
            }
            let digit = (leaf_index >> (8 * level)) as u8;
            next = node.children().find(|&(d, _)| d == digit).map(|(_, r)| r);
        }
    }
    let mut out = KVVec::new();
    let mut chunk = KVVec::from_elem(0, data.len(), GFP_KERNEL)?;
    chunk.as_mut_slice().copy_from_slice(data);
    let chunk = remember(&mut out, chunk, |digest| {
        keys::chunk(&id, leaf_index, generation, 0, digest, name_key)
    })?;
    let leaf = edit_leaf(objects, next, part, chunk, &mut usage)?;
    let mut tip = remember(&mut out, leaf, |digest| keys::leaf(&id, digest, name_key))?;
    for (level, old) in parents.into_iter().enumerate().take(depth + 1) {
        let digit = (leaf_index >> (8 * level)) as u8;
        let node = edit_node(objects, old, digit, level as u8, tip, &mut usage)?;
        tip = remember(&mut out, node, |digest| {
            keys::node(&id, level as u8, digest, name_key)
        })?;
    }
    if !usage.within_budget() {
        return Err(code::ENOSPC);
    }
    let volume = volume.with_successor(generation, (tip.key, tip.digest));
    let encoded = volume.encode();
    let mut payload = KVVec::from_elem(0, encoded.len(), GFP_KERNEL)?;
    payload.as_mut_slice().copy_from_slice(&encoded);
    remember(&mut out, payload, |digest| {
        keys::semantic(&id, 2, generation, digest, name_key)
    })?;
    Ok(Edit {
        objects: out,
        volume,
        usage,
    })
}
