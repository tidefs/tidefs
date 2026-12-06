// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{takeover_budget::plan, Error, NonZeroU64, SourceRoot, BLOCK};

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
    let mut owner = LocalPool::create_new(&path, id, size).unwrap();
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
        SourceRoot::floor(stamp.generation.get()),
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
    let mut p = LocalPool::import(&path, id, stamp.generation.get()).unwrap();
    assert_eq!(
        p.view().unwrap().remaining_append_bytes(),
        size - LABEL_AREA_BYTES - at - 2 * BLOCK
    );
}

#[test]
fn allocator_append_damaging_retained_data_cannot_grant_a_writer() {
    use super::{
        stage_takeover, Dataset, DatasetId, LocalPool, MemberIdentity, MemberReader,
        LABEL_AREA_BYTES,
    };
    use std::{fs, os::unix::fs::FileExt};
    use tidefs_canonical_frame::{FrameError, HEADER_BYTES};
    let t = tempfile::tempdir().unwrap();
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let vol = DatasetId([3; 16]);
    let size = 2 * LABEL_AREA_BYTES + 40 * BLOCK;
    for previous_only in [false, true] {
        let path = t
            .path()
            .join(if previous_only { "retained" } else { "current" });
        let mut p = LocalPool::create_new(&path, id, size).unwrap();
        p.create_volume(vol, 8192).unwrap();
        let chunk = |p: &LocalPool| match &p.catalog[&vol.0] {
            Dataset::Volume(v) => v.chunks[&0],
            _ => unreachable!(),
        };
        p.write_volume(vol, 0, b"earlier").unwrap();
        let previous = chunk(&p);
        let stamp = p.write_volume(vol, 0, b"current").unwrap();
        let current = chunk(&p);
        assert_ne!(current.offset, previous.offset);
        let start = size - LABEL_AREA_BYTES - p.view().unwrap().remaining_append_bytes();
        drop(p);
        let f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        f.write_all_at(b"!", start).unwrap();
        f.sync_all().unwrap();
        let before = fs::read(&path).unwrap();
        let damage = (if previous_only { previous } else { current }).offset + HEADER_BYTES as u64;
        let result = LocalPool::import_checked_using(
            &path,
            id,
            SourceRoot::floor(stamp.generation.get()),
            0,
            |_| Ok(()),
            MemberReader::stabilize_selected,
            |writer, g| {
                let placement = stage_takeover(writer, g)?;
                // The allocator, root frames and labels remain authentic. Damage occurs
                // after the initial graph scan and outside the successful append slot.
                f.write_all_at(b"?", damage)?;
                f.sync_all()?;
                Ok(placement)
            },
        );
        assert!(
            matches!(result, Err(Error::Frame(FrameError::DigestMismatch))),
            "takeover missed damage to a retained chunk"
        );
        let after = fs::read(&path).unwrap();
        let label = LABEL_AREA_BYTES as usize;
        assert!(
            before[..label] == after[..label]
                && before[before.len() - label..] == after[after.len() - label..]
        );
        // There is no implicit repair or fallback to another user's bytes.
        let r = MemberReader::open(&path, id).unwrap();
        assert_eq!(r.recover_root(0).unwrap().stamp, stamp);
        assert!(matches!(
            r.recover_pool(0),
            Err(Error::Frame(FrameError::DigestMismatch))
        ));
        drop(r);
        f.write_all_at(&before[damage as usize..damage as usize + 1], damage)
            .unwrap();
        f.sync_all().unwrap();
        let mut p = LocalPool::import(&path, id, stamp.generation.get()).unwrap();
        assert_eq!(
            p.view().unwrap().read_volume(vol, 0, 7).unwrap(),
            b"current"
        );
    }
}
