// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

#[test]
fn folds_both_grants_into_one_verified_checkpoint() {
    let id = Identity { pool: [1; 16], member: [2; 16] };
    let format = Format::new(id, DatasetId([3; 16]), 64).unwrap();
    let locator = |grain, sequence| Locator { grain, epoch: 1, sequence, digest: [0; 32] };
    let mappings = core::array::from_fn(|i| locator(i as u64, i as u64 + 1));
    let view = Retained { generation: 1, mappings };
    let reference = |slot, sequence| ArenaRef { slot, epoch: 1, sequence, digest: [0; 32] };
    let mut retained = [0; FRAME_BYTES];
    let view_ref = format.encode_view(view, reference(VIEW_SLOT, 4), &mut retained).unwrap();
    let mut allocations = [Allocation::default(); MAX_GRAINS];
    for loc in mappings {
        allocations[loc.grain as usize] = Allocation {
            epoch: loc.epoch,
            sequence: loc.sequence,
            introduced: 1,
            death: 0,
        };
    }
    let inode = Inode { version: 1, changed_ns: 0 };
    let before = State { view: view_ref, inodes: [inode; 2], mappings, allocations };
    let previous = reference(0, 8);
    let mut next = Choice {
        generation: 3,
        root: reference(BANK_PAGES as u64, 13),
        predecessor: [1; 32],
    };
    let replace = |mapping: usize, grain, sequence| Replace {
        old: mappings[mapping],
        new: Locator { digest: [7; 32], ..locator(grain, sequence) },
    };
    let first = Edit {
        first: 0,
        old_inode: inode,
        changed_ns: 3,
        replace: [Some(replace(0, 3, 9)), Some(replace(1, 4, 10))],
        reclaim: [None; 2],
    };
    let second = Edit { first: 2, replace: [Some(replace(2, 5, 12)), None], ..first };
    let pair = [(11, first), (13, second)];
    let alias = Edit { replace: [Some(replace(2, 4, 12)), None], ..second };
    for rejected in [[pair[1], pair[0]], [(12, first), pair[1]], [pair[0], (13, alias)]] {
        assert_eq!(format.fold_pair(next, previous, &before, view, rejected), Err(Error::Edit));
    }
    let (after, frames) = format.fold_pair(next, previous, &before, view, pair).unwrap();
    next.root = format.reference(next.root, &frames[0]);
    let read = |slot| {
        if slot == VIEW_SLOT {
            Ok(retained)
        } else {
            Ok(frames[(slot - next.root.slot) as usize])
        }
    };
    let reopened: Result<_> = format.replay(next, read);
    assert_eq!(reopened, Ok((after.clone(), view)));
    assert_eq!(after.mappings.map(|r| r.grain), [3, 4, 5]);
    assert_eq!(after.inodes.map(|i| i.version), [2; 2]);
    for grain in 0..3 {
        assert_eq!(after.allocations[grain].death, 3);
        assert_eq!(after.allocations[grain + 3].introduced, 3);
        assert_eq!(before.allocations[grain].death, 0);
    }
}
