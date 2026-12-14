// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One offline fold. Do not retire or reuse the source window.
use super::*;
use tidefs_canonical_frame::overwrite_arena::compact::{Allocation, BANK_PAGES as CHECKPOINT_BANK};

pub(super) const DESCRIPTOR_SLOT: u64 = BANK_START + 2 + 2 * BANK_PAGES;
const _: () = assert!(DESCRIPTOR_SLOT < ARENA_SLOTS);
const MAGIC: &[u8; 8] = b"TIDQIFD1";
const ROOT_SEQUENCE: u64 = POSITIONS as u64 + 4;
const FIRST_GRAIN: u64 = 3;

fn descriptor(choice: Choice, digest: Digest, tail: Digest) -> [u8; FRAME_BYTES] {
    let mut frame = [0; FRAME_BYTES];
    frame[..8].copy_from_slice(MAGIC);
    frame[8..40].copy_from_slice(&choice.predecessor);
    frame[40..72].copy_from_slice(&digest);
    frame[72..104].copy_from_slice(&tail);
    put(&mut frame, 104, POSITIONS as u64);
    frame
}

/// The selected descriptor records coverage and addresses the canonical
/// checkpoint. Reading it does not depend on the old log or its sentinel.
pub(super) fn read_descriptor(member: &Member, choice: Choice) -> Result<Choice> {
    if choice.generation != 4 || choice.root.epoch != 2 || choice.root.sequence != ROOT_SEQUENCE {
        return Err(invalid());
    }
    let mut frame = [0; FRAME_BYTES];
    member
        .file
        .read_exact_at(&mut frame, page(DESCRIPTOR_SLOT))
        .map_err(compact_io)?;
    let digest = field(&frame, 40);
    let tail = field(&frame, 72);
    if !exact_tag(&choice.root.digest, blake3::hash(&frame).as_bytes())
        || frame != descriptor(choice, digest, tail)
        || tail == [0; 32]
    {
        return Err(invalid());
    }
    Ok(Choice {
        root: ArenaRef {
            slot: CHECKPOINT_BANK as u64,
            digest,
            ..choice.root
        },
        ..choice
    })
}

fn stage(
    member: &Member,
    selected: Choice,
    predecessor: Digest,
    mut state: State,
    view: Retained,
    live: &Bodies,
    prefix: &Prefix,
) -> Result<Choice> {
    let mut next = Choice {
        generation: selected.generation.checked_add(1).ok_or_else(invalid)?,
        predecessor,
        root: ArenaRef {
            slot: CHECKPOINT_BANK as u64,
            epoch: selected.root.epoch,
            sequence: ROOT_SEQUENCE,
            digest: [0; 32],
        },
    };
    if next.generation != 4 || next.root.epoch != 2 {
        return Err(invalid());
    }
    // Reserve all destinations in the alternate bank and in free, fixed
    // canonical grains before the first write. The selected envelope names
    // the base bank at 0, the retained page, and the inline source bank.
    let mut targets = [0u64; 3];
    for (i, dst) in targets.iter_mut().enumerate() {
        let grain = FIRST_GRAIN + i as u64;
        if state.allocations[grain as usize] != Allocation::default() {
            return Err(invalid());
        }
        *dst = member.geometry.data_offset(grain).ok_or_else(invalid)?;
        let loc = &mut state.mappings[i];
        state.allocations[loc.grain as usize].death = next.generation;
        let sequence = POSITIONS as u64 + 1 + i as u64;
        *loc = Locator {
            grain,
            epoch: next.root.epoch,
            sequence,
            digest: *blake3::hash(&live[i]).as_bytes(),
        };
        state.allocations[grain as usize] = Allocation {
            epoch: loc.epoch,
            sequence,
            introduced: next.generation,
            death: 0,
        };
    }
    for (inode, version) in state.inodes.iter_mut().zip(prefix.versions) {
        inode.version = version;
    }
    let frames = member
        .format
        .encode_checkpoint(next, &state, view)
        .map_err(|_| invalid())?;
    for (offset, body) in targets.into_iter().zip(live) {
        member.file.write_all_at(body, offset).map_err(compact_io)?;
    }
    for (index, frame) in frames.iter().enumerate() {
        member
            .file
            .write_all_at(frame, page(next.root.slot + index as u64))
            .map_err(compact_io)?;
    }
    let digest = member.format.reference(next.root, &frames[0]).digest;
    let frame = descriptor(next, digest, prefix.last);
    member
        .file
        .write_all_at(&frame, page(DESCRIPTOR_SLOT))
        .map_err(compact_io)?;
    next.root.slot = DESCRIPTOR_SLOT;
    next.root.digest = *blake3::hash(&frame).as_bytes();
    Ok(next)
}

pub fn fold(
    path: &Path,
    locks: &Path,
    id: Identity,
    dataset: DatasetId,
    key: &Digest,
) -> Result<()> {
    with_layout(path, locks, id, dataset, true, |member| {
        let key = layout_key(key);
        let Recovered {
            live,
            retained,
            armed,
            state,
            view,
            selected,
        } = load(member, &key, ReadPolicy::Append)?;
        if selected.root.slot != DESCRIPTOR_SLOT
            && !armed
                .as_ref()
                .is_some_and(|(_, prefix)| prefix.count == POSITIONS)
        {
            return Err(invalid());
        }
        let selector_key = member.format.selector_key(&key);
        let ctx = |e| refusal(format!("inline fixture fold: {e:?}"));
        let mut publisher = Selector::new(&member.file, &selector_key, id)
            .repair(|choice| {
                if choice != selected {
                    return Err(SelectorError::ExactChoiceChanged);
                }
                // load verified this closure under the same exclusive claim.
                Ok(())
            })
            .map_err(ctx)?;
        if selected.root.slot == DESCRIPTOR_SLOT {
            // Converged pages could have survived a failed normal wait in
            // the kernel. Repair may not have had anything to write or sync.
            member.file.sync_data().map_err(compact_io)?;
            let checked = Selector::new(&member.file, &selector_key, id)
                .recover(|choice| {
                    if choice != selected {
                        return Err(SelectorError::ExactChoiceChanged);
                    }
                    read_bodies(member, &key, choice, ReadPolicy::Cold)
                        .map(|_| ())
                        .map_err(|_| SelectorError::UnverifiedClosure)
                })
                .map_err(ctx)?;
            if checked.repair_mask != 0 {
                return Err(invalid());
            }
            return Ok(());
        }
        let (_, prefix) = armed.ok_or_else(invalid)?;
        let next = stage(
            member,
            selected,
            publisher.head().map_err(ctx)?.tag(),
            state,
            view,
            &live,
            &prefix,
        )?;
        publisher
            .publish(next, |choice| {
                let checked = read_bodies(member, &key, choice, ReadPolicy::Cold)
                    .map_err(|_| SelectorError::UnverifiedClosure)?;
                if checked.armed.is_some()
                    || checked.live != live
                    || checked.retained != retained
                    || checked.view != view
                    || checked.state.inodes.map(|inode| inode.version) != prefix.versions
                {
                    return Err(SelectorError::UnverifiedClosure);
                }
                Ok(())
            })
            .map_err(ctx)
    })
}
