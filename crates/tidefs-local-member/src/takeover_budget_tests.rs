// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{takeover_budget::plan, Error, NonZeroU64, BLOCK};

#[test]
fn generation_denial_precedes_scan_and_plain_takeover_can_use_the_last_generation() {
    let last = NonZeroU64::new(u64::MAX).unwrap();
    let prior = NonZeroU64::new(u64::MAX - 1).unwrap();
    for (tip, frames) in [(last, 0), (last, 1), (prior, 1)] {
        assert!(matches!(
            plan(tip, frames, 0, 0, || panic!("scan on exhausted generation")),
            Err(Error::RootGenerationExhausted)
        ));
    }
    let p = plan(prior, 0, BLOCK, BLOCK, || Ok(BLOCK)).unwrap();
    assert_eq!(p.into_parts(), (last, BLOCK, false));
    assert!(matches!(
        plan(prior, 0, 0, BLOCK, || Err(Error::InvalidOffset)),
        Err(Error::InvalidOffset)
    ));
}

#[test]
fn admission_checks_full_and_exact_fit_without_u64_wrap() {
    let end = u64::MAX / BLOCK * BLOCK;
    let start = end - 2 * BLOCK;
    let g = NonZeroU64::MIN;
    for (next, bytes) in [
        (start, Some(2 * BLOCK)),
        (start + BLOCK, Some(0)),
        (end, None),
    ] {
        for frames in [0, 1, 2, u64::MAX] {
            let result = plan(g, frames, start, end, || Ok(next));
            if bytes.is_some_and(|b| frames <= b / BLOCK) {
                assert_eq!(
                    result.unwrap().into_parts(),
                    (g.checked_add(1).unwrap(), next, next != start)
                );
            } else {
                assert!(matches!(result, Err(Error::NoSpace)));
            }
        }
    }
    for next in [start - BLOCK, end + 1] {
        assert!(matches!(
            plan(g, 0, start, end, || Ok(next)),
            Err(Error::InvalidAllocation)
        ));
    }
}

#[test]
fn authentic_but_wrong_allocator_cannot_publish_takeover() {
    use super::{
        allocator_frontier, LocalPool, MemberIdentity, MemberReader, Tree, LABEL_AREA_BYTES,
    };
    use std::{fs, os::unix::fs::FileExt};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let size = 2 * LABEL_AREA_BYTES + 20 * BLOCK;
    let owner = LocalPool::create_new(&path, id, size).unwrap();
    let view = owner.view().unwrap();
    let stamp = view.stamp();
    let start = size - LABEL_AREA_BYTES - view.remaining_append_bytes();
    drop(view);
    drop(owner);
    let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.write_all_at(b"!", start + 7).unwrap();
    f.sync_all().unwrap();
    drop(f);
    let before = fs::read(&path).unwrap();
    let at = start + BLOCK;
    let result = LocalPool::import_checked_using(
        &path,
        id,
        stamp.generation.get(),
        0,
        |_| Ok(()),
        MemberReader::stabilize_selected,
        |writer, g| {
            allocator_frontier::stage(writer, g, |w, key, _planned| {
                // Right member, key, revision, slot and digest. An empty free
                // tree is canonical, but falsely says no space is left.
                let wrong = Tree::Free.encode(&[])?;
                let p = w.persist_frame(key, &wrong)?;
                assert_eq!(p.offset, at);
                assert_eq!(w.reader().read_frame(&p)?, wrong);
                Ok(p)
            })
        },
    );
    assert!(
        matches!(result, Err(Error::InvalidAllocation)),
        "inconsistent allocator admitted"
    );
    let after = fs::read(&path).unwrap();
    assert!(after[..at as usize] == before[..at as usize]);
    assert!(after[(at + BLOCK) as usize..] == before[(at + BLOCK) as usize..]);
    assert!(before != after);
    let r = MemberReader::open(&path, id).unwrap();
    assert_eq!(r.recover_pool(0).unwrap().stamp(), stamp);
    drop(r);
    // The failed allocator is now itself abandoned, not a reason to lose
    // all subsequent space or reuse its slot. A normal import skips it.
    let p = LocalPool::import(&path, id, stamp.generation.get()).unwrap();
    assert_eq!(
        p.view().unwrap().remaining_append_bytes(),
        size - LABEL_AREA_BYTES - at - 2 * BLOCK
    );
}
