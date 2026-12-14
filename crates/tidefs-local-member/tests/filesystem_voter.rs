// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]

use std::{fs, os::unix::fs::FileExt, path::Path};
use tidefs_canonical_frame::FRAME_BYTES;
use tidefs_local_member::{
    DatasetId, Error, FilesystemApplyCursor, FilesystemBinding, FilesystemRenameStamp,
    FilesystemVoterMember, LocalPool, MemberIdentity, MemberReader, RenameMode, LABEL_AREA_BYTES,
};

const ID: MemberIdentity = MemberIdentity {
    pool: [1; 16],
    member: [2; 16],
};
const FS: DatasetId = DatasetId([4; 16]);
const JOURNAL: [u8; 32] = [3; 32];

fn created(path: &Path) -> LocalPool {
    created_with_frames(path, 96)
}

fn created_with_frames(path: &Path, frames: u64) -> LocalPool {
    let mut pool =
        LocalPool::create_new(path, ID, 2 * LABEL_AREA_BYTES + frames * FRAME_BYTES as u64)
            .unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"source", b"kept file").unwrap();
    pool.create_file(FS, b"target", b"displaced file").unwrap();
    pool
}

fn verified(path: &Path) -> [u8; 32] {
    MemberReader::open(path, ID)
        .unwrap()
        .recover_pool(0)
        .unwrap()
        .verified_filesystem_seed(FS)
        .unwrap()
}

#[test]
fn voter_observations_and_edits_require_all_retained_data() {
    use std::num::NonZeroU64;
    use tidefs_canonical_frame::FrameError;
    use tidefs_local_member::FileEdit;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("voter");
    drop(created(&path));
    let seed = verified(&path);
    let binding = FilesystemBinding {
        dataset: FS,
        slot: 1,
        seed,
        journal: JOURNAL,
    };
    LocalPool::bind_filesystem(&path, ID, FS, 1, seed, || Ok(((), JOURNAL))).unwrap();
    let mut voter = FilesystemVoterMember::open(&path, ID, binding, |_| {
        Ok(FilesystemApplyCursor::from_seed(seed))
    })
    .unwrap();
    let file = voter.lookup(b"source").unwrap().unwrap();
    let sibling = voter.lookup(b"target").unwrap().unwrap();
    assert!(file.inode < sibling.inode);
    assert_eq!((file.size, file.links), (9, 1));
    assert_eq!(voter.lookup(b"missing").unwrap(), None);
    let missing = NonZeroU64::MAX;
    assert_eq!(voter.read_inode(missing, 0, 1).unwrap(), None);
    for (offset, size, expected) in [
        (0, 0, &b""[..]),
        (1, 3, b"ept"),
        (5, u32::MAX, b"file"),
        (u64::MAX, 1, b""),
    ] {
        assert_eq!(
            voter.read_inode(file.inode, offset, size).unwrap(),
            Some((file, expected.to_vec()))
        );
    }

    // Damage only the later inode after opening and reading the first.
    let bytes = fs::read(&path).unwrap();
    let mut matches = bytes.windows(b"displaced file".len());
    let at = matches.position(|w| w == b"displaced file").unwrap();
    assert!(!matches.any(|w| w == b"displaced file"));
    let disk = fs::OpenOptions::new().write(true).open(&path).unwrap();
    let check_damage = |voter: &mut FilesystemVoterMember| {
        let edit = FileEdit::Resize { size: 5 };
        let (after, _) = voter.plan_committed_file_edit(file.inode, edit).unwrap();
        let cursor = voter.cursor();
        let stamp = FilesystemRenameStamp {
            index: 2,
            term: 1,
            entry: [9; 32],
            before: cursor.root(),
            after,
        };
        // A successful uncached verification and a warm receipt must not
        // hide later sibling (or predecessor-only) damage.
        voter.verify_selected().unwrap();
        voter.verify_selected().unwrap();
        disk.write_all_at(b"!", at as u64).unwrap();
        disk.sync_all().unwrap();
        assert!(matches!(
            voter.verify_selected(),
            Err(Error::Frame(FrameError::DigestMismatch))
        ));
        assert!(matches!(
            voter.entries(),
            Err(Error::Frame(FrameError::DigestMismatch))
        ));
        // A successful plan before damage cannot authorize applying it.
        assert!(matches!(
            voter.apply_committed_file_edit(stamp, file.inode, edit),
            Err(Error::Frame(FrameError::DigestMismatch))
        ));
        assert_eq!(voter.cursor(), cursor);
        for inode in [file.inode, missing] {
            assert!(matches!(
                voter.plan_committed_file_edit(inode, edit),
                Err(Error::Frame(FrameError::DigestMismatch))
            ));
        }
        for name in [b"source".as_slice(), b"target", b"missing"] {
            assert!(matches!(
                voter.lookup(name),
                Err(Error::Frame(FrameError::DigestMismatch))
            ));
        }
        for inode in [file.inode, sibling.inode, missing] {
            assert!(matches!(
                voter.read_inode(inode, 0, 1),
                Err(Error::Frame(FrameError::DigestMismatch))
            ));
        }
        disk.write_all_at(&bytes[at..at + 1], at as u64).unwrap();
        disk.sync_all().unwrap();
        voter.verify_selected().unwrap();
        assert_eq!(
            voter.entries().unwrap(),
            vec![
                (b"source".to_vec(), file.inode),
                (b"target".to_vec(), sibling.inode),
            ]
        );
        assert_eq!(voter.lookup(b"source").unwrap(), Some(file));
        assert_eq!(voter.lookup(b"missing").unwrap(), None);
    };
    check_damage(&mut voter);

    // Commit another version of this inode, then damage the old frame
    // again. Only the predecessor needs it now, but it must still veto.
    let edit = FileEdit::Write {
        offset: 0,
        bytes: b"X",
    };
    let (after, demand) = voter.plan_committed_file_edit(sibling.inode, edit).unwrap();
    voter.check_edit_space(demand).unwrap();
    let stamp = FilesystemRenameStamp {
        index: 1,
        term: 1,
        entry: [8; 32],
        before: seed,
        after,
    };
    voter
        .apply_committed_file_edit(stamp, sibling.inode, edit)
        .unwrap();
    assert_eq!(
        voter.read_inode(sibling.inode, 0, 1).unwrap().unwrap().1,
        b"X"
    );
    check_damage(&mut voter);
    assert_eq!(
        voter.read_inode(sibling.inode, 0, 1).unwrap().unwrap().1,
        b"X"
    );
}

#[test]
fn edit_plans_match_independently_recovered_roots() {
    use tidefs_local_member::FileEdit;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("voter");
    drop(created(&path));
    let seed = verified(&path);
    let binding = FilesystemBinding {
        dataset: FS,
        slot: 1,
        seed,
        journal: JOURNAL,
    };
    LocalPool::bind_filesystem(&path, ID, FS, 1, seed, || Ok(((), JOURNAL))).unwrap();
    let voter = FilesystemVoterMember::open(&path, ID, binding, |_| {
        Ok(FilesystemApplyCursor::from_seed(seed))
    })
    .unwrap();
    let inode = voter.lookup(b"source").unwrap().unwrap().inode;
    let before = fs::read(&path).unwrap();
    for (i, (edit, expected)) in [
        (FileEdit::Resize { size: 0 }, &b""[..]),
        (FileEdit::Resize { size: 4 }, b"kept"),
        (FileEdit::Resize { size: 9 }, b"kept file"),
        (FileEdit::Resize { size: 11 }, b"kept file\0\0"),
        (
            FileEdit::Write {
                offset: 11,
                bytes: b"!",
            },
            b"kept file\0\0!",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let other = temp.path().join(i.to_string());
        created(&other)
            .set_file_contents(FS, b"source", expected)
            .unwrap();
        let (after, cost) = voter.plan_committed_file_edit(inode, edit).unwrap();
        assert_eq!(after, verified(&other));
        assert_eq!(cost, FilesystemVoterMember::FILE_EDIT_FRAMES);
    }
    for edit in [
        FileEdit::Resize { size: u64::MAX },
        FileEdit::Write {
            offset: 0,
            bytes: b"",
        },
    ] {
        assert!(matches!(
            voter.plan_committed_file_edit(inode, edit),
            Err(Error::ProfileLimit)
        ));
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn exact_prefix_reopens_selected_rename_only() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("voter");
    let reference = temp.path().join("reference");
    drop(created(&path));
    let mut local = created(&reference);
    let seed = verified(&path);
    local.rename_file(FS, b"source", b"target").unwrap();
    drop(local);
    let expected = verified(&reference);
    let initial = FilesystemApplyCursor::from_seed(seed);
    let binding = FilesystemBinding {
        dataset: FS,
        slot: 1,
        seed,
        journal: JOURNAL,
    };
    LocalPool::bind_filesystem(&path, ID, FS, 1, seed, || Ok(((), JOURNAL))).unwrap();

    let entry = FilesystemRenameStamp {
        index: 4,
        term: 2,
        entry: [8; 32],
        before: seed,
        after: expected,
    };
    let cursor = initial.advance(entry).unwrap();
    let forged = initial
        .advance(FilesystemRenameStamp {
            entry: [9; 32],
            ..entry
        })
        .unwrap();
    let mut voter = FilesystemVoterMember::open(&path, ID, binding, |count| {
        assert_eq!(count, 0);
        Ok(initial)
    })
    .unwrap();
    let before = fs::read(&path).unwrap();
    // Correct logical result but missing the frame for the pruned inode.
    assert!(matches!(
        voter.apply_committed_rename(entry, b"source", b"target", RenameMode::Replace, 5),
        Err(Error::FilesystemBindingMismatch)
    ));
    assert!(matches!(
        voter.apply_committed_rename(entry, b"source", b"wrong", RenameMode::Replace, 5),
        Err(Error::FilesystemBindingMismatch)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(voter);

    let mut voter = FilesystemVoterMember::open(&path, ID, binding, |_| Ok(initial)).unwrap();
    voter
        .apply_committed_rename(entry, b"source", b"target", RenameMode::Replace, 6)
        .unwrap();
    assert_eq!(voter.cursor(), cursor);
    assert_eq!(voter.read(b"target").unwrap(), b"kept file");
    assert!(matches!(voter.read(b"source"), Err(Error::NameNotFound)));
    drop(voter);

    let before = fs::read(&path).unwrap();
    assert!(matches!(
        LocalPool::import(&path, ID, 0),
        Err(Error::FilesystemVoterBound)
    ));
    for wrong in [initial, forged] {
        assert!(matches!(
            FilesystemVoterMember::open(&path, ID, binding, |_| Ok(wrong)),
            Err(Error::FilesystemBindingMismatch)
        ));
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    let mut voter = FilesystemVoterMember::open(&path, ID, binding, |count| {
        assert_eq!(count, 1);
        Ok(cursor)
    })
    .unwrap();
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        voter.apply_committed_rename(entry, b"source", b"target", RenameMode::Replace, 6),
        Err(Error::FilesystemBindingMismatch)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(voter.read(b"target").unwrap(), b"kept file");
}

#[test]
fn descriptor_cuts_select_old_namespace_and_cursor_or_new_pair() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let reference = t.path().join("reference");
    drop(created(&path));
    let seed = verified(&path);
    let mut local = created(&reference);
    local.rename_file(FS, b"source", b"target").unwrap();
    drop(local);
    let after = verified(&reference);
    let binding = FilesystemBinding {
        dataset: FS,
        slot: 1,
        seed,
        journal: JOURNAL,
    };
    let initial = FilesystemApplyCursor::from_seed(seed);
    let entry = FilesystemRenameStamp {
        index: 6,
        term: 2,
        entry: [8; 32],
        before: seed,
        after,
    };
    let cursor = initial.advance(entry).unwrap();
    LocalPool::bind_filesystem(&path, ID, FS, 1, seed, || Ok(((), JOURNAL))).unwrap();
    let mut voter = FilesystemVoterMember::open(&path, ID, binding, |_| Ok(initial)).unwrap();
    let prior = fs::read(&path).unwrap();
    let published = voter
        .apply_committed_rename(entry, b"source", b"target", RenameMode::Replace, 6)
        .unwrap();
    drop(voter);
    let b = FRAME_BYTES;
    let primary = (1 + published.generation.get() as usize % 2) * b;
    let end = fs::read(&path).unwrap();
    let backup = end.len() - LABEL_AREA_BYTES as usize + primary;
    let older = &prior[primary..primary + b];
    let newer = &end[primary..primary + b];
    let mut torn = newer.to_vec();
    torn[b - 32..].copy_from_slice(&older[b - 32..]);
    let body = LABEL_AREA_BYTES as usize..end.len() - LABEL_AREA_BYTES as usize;
    let edited: Vec<_> = body
        .step_by(b)
        .filter(|&at| prior[at..at + b] != end[at..at + b])
        .collect();
    assert_eq!(
        edited.len(),
        6,
        "replacement lost an append-only dependency"
    );
    for (n, (front, back, keep, applied)) in [
        (older, older, 0, false),
        (older, older, 1, false),
        (older, older, 5, false),
        (older, older, 6, false),
        (older, torn.as_slice(), 6, false),
        (older, newer, 6, true),
        (torn.as_slice(), newer, 6, true),
        (newer, newer, 6, true),
    ]
    .into_iter()
    .enumerate()
    {
        let branch = t.path().join(format!("cut-{n}"));
        fs::copy(&path, &branch).unwrap();
        let f = fs::OpenOptions::new().write(true).open(&branch).unwrap();
        f.write_all_at(front, primary as u64).unwrap();
        f.write_all_at(back, backup as u64).unwrap();
        // Before either descriptor is written, a cut may leave an arbitrary
        // subset of new leaves, including a torn leaf at the next free slot.
        for (i, &at) in edited.iter().enumerate().skip(keep) {
            if i == keep {
                f.write_all_at(&prior[at + b / 2..at + b], (at + b / 2) as u64)
                    .unwrap();
            } else {
                f.write_all_at(&prior[at..at + b], at as u64).unwrap();
            }
        }
        f.sync_all().unwrap();
        drop(f);
        let untouched = fs::read(&branch).unwrap();
        assert!(matches!(
            LocalPool::import(&branch, ID, 0),
            Err(Error::FilesystemVoterBound)
        ));
        if applied {
            assert!(matches!(
                FilesystemVoterMember::open(&branch, ID, binding, |_| Ok(initial)),
                Err(Error::FilesystemBindingMismatch)
            ));
        }
        assert_eq!(fs::read(&branch).unwrap(), untouched);
        let mut voter = FilesystemVoterMember::open(&branch, ID, binding, |count| {
            assert_eq!(count, u64::from(applied));
            Ok(if count == 0 { initial } else { cursor })
        })
        .unwrap();
        if !applied {
            assert_eq!(voter.read(b"source").unwrap(), b"kept file");
            assert_eq!(voter.read(b"target").unwrap(), b"displaced file");
            voter
                .apply_committed_rename(entry, b"source", b"target", RenameMode::Replace, 6)
                .unwrap();
        }
        assert_eq!(voter.cursor(), cursor);
        assert_eq!(voter.read(b"target").unwrap(), b"kept file");
        assert!(matches!(voter.read(b"source"), Err(Error::NameNotFound)));
    }
}

#[test]
fn two_interrupted_attempts_leave_exact_fit_or_one_frame_short() {
    let temp = tempfile::tempdir().unwrap();
    let reference = temp.path().join("reference");
    let mut local = created(&reference);
    local.rename_file(FS, b"source", b"target").unwrap();
    drop(local);
    let after = verified(&reference);
    for (tail, offer) in [(11, 4), (12, 5), (13, 5), (14, 6)] {
        let path = temp.path().join(format!("member-{tail}"));
        // Two files and enrollment, then a 32-frame warm reservation.
        drop(created_with_frames(&path, 22 + 32 + tail));
        let seed = verified(&path);
        LocalPool::bind_filesystem(&path, ID, FS, 1, seed, || Ok(((), JOURNAL))).unwrap();
        let binding = FilesystemBinding {
            dataset: FS,
            slot: 1,
            seed,
            journal: JOURNAL,
        };
        let entry = FilesystemRenameStamp {
            index: 6,
            term: 2,
            entry: [8; 32],
            before: seed,
            after,
        };
        let open = || {
            FilesystemVoterMember::open(&path, ID, binding, |_| {
                Ok(FilesystemApplyCursor::from_seed(seed))
            })
            .unwrap()
        };
        let apply = |mut voter: FilesystemVoterMember| {
            voter.apply_committed_rename(entry, b"source", b"target", RenameMode::Replace, 6)
        };
        // Below 44 free frames not even a five-frame rename fits. Only
        // the 46-frame case can promise this six-frame replacement. Replay
        // must still check actual space for an older committed decision.
        assert_eq!(open().enrollment_limit().unwrap().1, Some(offer));
        for _ in 0..2 {
            let before = fs::read(&path).unwrap();
            let published = apply(open()).unwrap();
            // Undo only the edited descriptor. Retain the takeover, both
            // seals and every submitted frame as of a cut before backup.
            let sector = (1 + published.generation.get() as usize % 2) * FRAME_BYTES;
            let backup = before.len() - LABEL_AREA_BYTES as usize + sector;
            let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
            for at in [sector, backup] {
                f.write_all_at(&before[at..at + FRAME_BYTES], at as u64)
                    .unwrap();
            }
            f.sync_all().unwrap();
        }
        let before = fs::read(&path).unwrap();
        let voter = open();
        // Seven frames went to the interrupted retry. The next takeover
        // needs one more allocator before it can append the replacement.
        let remaining = tail - 7 - 1;
        voter.check_edit_space(remaining).unwrap();
        assert!(matches!(
            voter.check_edit_space(remaining + 1),
            Err(Error::NoSpace)
        ));
        if tail < 14 {
            assert!(matches!(apply(voter), Err(Error::NoSpace)));
            assert_eq!(fs::read(&path).unwrap(), before);
        } else {
            apply(voter).unwrap();
        }
    }
}

#[test]
fn mixed_batch_cut_leaves_one_prefix_allocator_and_room_to_retry() {
    use tidefs_local_member::FileEdit;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("voter");
    let bytes = 2 * LABEL_AREA_BYTES + 19 * FRAME_BYTES as u64;
    let mut local = LocalPool::create_reclaimable(&path, ID, bytes).unwrap();
    local.create_filesystem(FS).unwrap();
    local.create_file(FS, b"source", b"0").unwrap();
    drop(local);
    let seed = verified(&path);
    let binding = FilesystemBinding {
        dataset: FS,
        slot: 1,
        seed,
        journal: JOURNAL,
    };
    LocalPool::bind_filesystem(&path, ID, FS, 1, seed, || Ok(((), JOURNAL))).unwrap();
    let open = |cursor| FilesystemVoterMember::open(&path, ID, binding, |_| Ok(cursor)).unwrap();
    let mut voter = open(FilesystemApplyCursor::from_seed(seed));
    assert_eq!(voter.enrollment_limit().unwrap().1, None);
    let inode = voter.lookup(b"source").unwrap().unwrap().inode;
    for i in 1..=3 {
        let edit = FileEdit::Write {
            offset: 0,
            bytes: &[i],
        };
        let cursor = voter.cursor();
        let (after, demand) = voter.plan_committed_file_edit(inode, edit).unwrap();
        let stamp = FilesystemRenameStamp {
            index: u64::from(i),
            term: 1,
            entry: [i; 32],
            before: cursor.root(),
            after,
        };
        voter.check_edit_space(demand).unwrap();
        let before = fs::read(&path).unwrap();
        let published = voter.apply_committed_file_edit(stamp, inode, edit).unwrap();
        if i == 2 {
            // Three prefix holes plus the final three append positions.
            // Cut just before selection. The seal remains at the end, so
            // takeover must use a hole below the previous frontier.
            drop(voter);
            let end = bytes - LABEL_AREA_BYTES;
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let sector = (1 + published.generation.get() % 2) * FRAME_BYTES as u64;
            for base in [0, end] {
                let mut limit = [0; 8];
                file.read_exact_at(&mut limit, base + 3 * FRAME_BYTES as u64 + 40)
                    .unwrap();
                assert_eq!(u64::from_le_bytes(limit), end);
                let at = (base + sector) as usize;
                file.write_all_at(&before[at..at + FRAME_BYTES], at as u64)
                    .unwrap();
            }
            file.sync_all().unwrap();
            drop(file);
            voter = open(cursor);
            voter.check_edit_space(demand).unwrap();
            voter.apply_committed_file_edit(stamp, inode, edit).unwrap();
        }
        assert_eq!(voter.cursor(), cursor.advance(stamp).unwrap());
        assert_eq!(voter.read(b"source").unwrap(), [i]);
    }
}
