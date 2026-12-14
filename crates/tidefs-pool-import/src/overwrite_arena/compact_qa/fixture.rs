// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_canonical_frame::overwrite_arena::{
    compact::{Allocation, Edit, Inode, Locator, Replace, MAX_GRAINS, VIEW_SLOT},
    ArenaRef, SELECTOR_OFFSETS,
};

pub fn create(
    path: &Path,
    id: Identity,
    dataset: DatasetId,
    key: &[u8; 32],
    grains: u64,
    delta: bool,
    tree_seed_bytes: bool,
) -> Result<Choice> {
    create_layout(
        path,
        id,
        dataset,
        key,
        (grains, delta, tree_seed_bytes),
        MAGIC,
    )
}

pub(super) fn create_layout(
    path: &Path,
    id: Identity,
    dataset: DatasetId,
    key: &[u8; 32],
    (grains, delta, tree_seed_bytes): (u64, bool, bool),
    magic: &[u8; 8],
) -> Result<Choice> {
    if !(8..=MAX_GRAINS as u64).contains(&grains) {
        return Err(refusal("compact fixture grain count"));
    }
    let codec = |e| refusal(format!("compact fixture: {e:?}"));
    let format = Format::new(id, dataset, grains as usize).map_err(codec)?;
    let temp = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| refusal("compact fixture needs a parent"))?,
    )
    .map_err(compact_io)?;
    let file = temp.as_file();
    let len = DATA_START + grains * GRAIN_BYTES + STAMP_RESERVE;
    file.set_len(len).map_err(compact_io)?;
    let stamp = stamp(magic, id, dataset, len);
    file.write_all_at(&stamp, 0).map_err(compact_io)?;
    file.write_all_at(&stamp, len - STAMP_BYTES)
        .map_err(compact_io)?;
    let reference = |slot, sequence| ArenaRef {
        slot,
        epoch: 1,
        sequence,
        digest: [0; 32],
    };
    let body = |grain, sequence, byte| -> Result<Locator> {
        let bytes = vec![byte; GRAIN_BYTES as usize];
        file.write_all_at(&bytes, DATA_START + grain * GRAIN_BYTES)
            .map_err(compact_io)?;
        Ok(Locator {
            grain,
            epoch: 1,
            sequence,
            digest: *blake3::hash(&bytes).as_bytes(),
        })
    };
    let [a, b, c] = *b"ABC";
    let mappings = if tree_seed_bytes {
        [body(0, 1, a)?, body(2, 3, c)?, body(1, 2, b)?]
    } else {
        [body(0, 1, a)?, body(1, 2, b)?, body(2, 3, c)?]
    };
    let retained = Retained {
        generation: 1,
        mappings,
    };
    let mut frame = [0; FRAME_BYTES];
    let page = |slot, bytes: &[u8]| {
        file.write_all_at(
            bytes,
            Geometry::page_offset(slot).expect("fixed compact slot"),
        )
        .map_err(compact_io)
    };
    let view = format
        .encode_view(retained, reference(VIEW_SLOT, 4), &mut frame)
        .map_err(codec)?;
    page(VIEW_SLOT, &frame)?;
    let mut allocations = [Allocation::default(); MAX_GRAINS];
    for loc in mappings {
        allocations[loc.grain as usize] = Allocation {
            epoch: loc.epoch,
            sequence: loc.sequence,
            introduced: 1,
            death: 0,
        };
    }
    let state = State {
        view,
        mappings,
        allocations,
        inodes: [Inode {
            version: 1,
            changed_ns: 0,
        }; 2],
    };
    let mut choice = Choice {
        generation: 2,
        predecessor: [9; 32],
        root: reference(0, 8),
    };
    let pack = format
        .encode_checkpoint(choice, &state, retained)
        .map_err(codec)?;
    for (i, bytes) in pack.iter().enumerate() {
        page(i as u64, bytes)?;
    }
    choice.root = format.reference(choice.root, &pack[0]);
    let selector_key = format.selector_key(key);
    if delta {
        let predecessor = choice
            .encode(&selector_key, id, &mut frame)
            .map_err(|e| refusal(format!("compact fixture selector: {e:?}")))?
            .tag();
        let next = Choice {
            generation: 3,
            predecessor,
            root: reference(4, 11),
        };
        let edit = Edit {
            first: 0,
            old_inode: state.inodes[0],
            changed_ns: 1,
            reclaim: [None; 2],
            replace: [
                Some(Replace {
                    old: mappings[0],
                    new: body(3, 9, b'X')?,
                }),
                None,
            ],
        };
        format
            .apply(next, choice.root, &state, retained, edit)
            .map_err(codec)?;
        let tip = format
            .encode_delta(next, choice.root, edit, &mut frame)
            .map_err(codec)?;
        page(tip.slot, &frame)?;
        choice = Choice { root: tip, ..next };
    }
    choice
        .encode(&selector_key, id, &mut frame)
        .map_err(|e| refusal(format!("compact fixture selector: {e:?}")))?;
    file.write_all_at(&frame, SELECTOR_OFFSETS[2])
        .map_err(compact_io)?;
    file.sync_data().map_err(compact_io)?;
    for &offset in &SELECTOR_OFFSETS[..2] {
        file.write_all_at(&frame, offset).map_err(compact_io)?;
    }
    file.sync_data().map_err(compact_io)?;
    temp.persist_noclobber(path)
        .map_err(|e| compact_io(e.error))?;
    Ok(choice)
}
