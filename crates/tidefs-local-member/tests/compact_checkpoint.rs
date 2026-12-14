// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable sparse file images. Do not mount or create a Pool label.

use std::{fs::File, io, os::unix::fs::FileExt};
use tidefs_canonical_frame::{
    overwrite_arena::{
        compact::{
            Allocation, Edit, Error, Format, Frame, Inode, Locator, Replace, Retained, State,
            BANK_PAGES, MAX_GRAINS, VIEW_SLOT,
        },
        ArenaRef, Choice, Geometry, Identity, DATA_START, GRAIN_BYTES, SELECTOR_OFFSETS,
    },
    DatasetId, FRAME_BYTES,
};
use tidefs_local_member::overwrite_selector::{Error as SelectorError, Selector};

const ID: Identity = Identity {
    pool: [1; 16],
    member: [2; 16],
};
const KEY: [u8; 32] = [3; 32];
const DATASET: DatasetId = DatasetId([4; 16]);
const GRAINS: u64 = 256;

fn locator(grain: u64, sequence: u64, byte: u8) -> Locator {
    Locator {
        grain,
        epoch: 1,
        sequence,
        digest: *blake3::hash(&vec![byte; GRAIN_BYTES as usize]).as_bytes(),
    }
}

fn reference(slot: u64, sequence: u64) -> ArenaRef {
    ArenaRef {
        slot,
        epoch: 1,
        sequence,
        digest: [0; 32],
    }
}

fn address(slot: u64) -> u64 {
    Geometry::page_offset(slot).unwrap()
}

fn io_read(file: &File, offset: u64) -> io::Result<Frame> {
    let mut frame = [0; FRAME_BYTES];
    file.read_exact_at(&mut frame, offset)?;
    Ok(frame)
}

struct Image {
    temp: tempfile::NamedTempFile,
    geometry: Geometry,
    format: Format,
    state: State,
    view: Retained,
    head: Choice,
}

impl Image {
    fn new() -> Self {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let bytes = DATA_START + GRAINS * GRAIN_BYTES;
        let geometry = Geometry::from_member_bytes(bytes, 0).unwrap();
        let format = Format::new(ID, DATASET, geometry.grains() as usize).unwrap();
        temp.as_file().set_len(bytes).unwrap();
        let mappings = [
            locator(0, 1, b'A'),
            locator(1, 2, b'B'),
            locator(2, 3, b'C'),
        ];
        let view = Retained {
            generation: 1,
            mappings,
        };
        let mut frame = [0; FRAME_BYTES];
        let view_ref = format
            .encode_view(view, reference(VIEW_SLOT, 4), &mut frame)
            .unwrap();
        temp.as_file()
            .write_all_at(&frame, address(VIEW_SLOT))
            .unwrap();
        let mut allocations = [Allocation::default(); MAX_GRAINS];
        for (i, loc) in mappings.iter().enumerate() {
            allocations[i] = Allocation {
                epoch: loc.epoch,
                sequence: loc.sequence,
                introduced: 1,
                death: 0,
            };
        }
        let mut image = Self {
            temp,
            geometry,
            format,
            view,
            state: State {
                view: view_ref,
                mappings,
                allocations,
                inodes: [Inode {
                    version: 1,
                    changed_ns: 0,
                }; 2],
            },
            head: Choice {
                generation: 2,
                root: reference(0, 8),
                predecessor: [9; 32],
            },
        };
        for (i, byte) in [b'A', b'B', b'C'].into_iter().enumerate() {
            image.body(i as u64, byte);
        }
        image.head = image.checkpoint(image.head, &image.state, 4);
        image.converge(image.head);
        image
    }

    fn file(&self) -> &File {
        self.temp.as_file()
    }

    fn body(&self, grain: u64, byte: u8) {
        self.file()
            .write_all_at(
                &vec![byte; GRAIN_BYTES as usize],
                self.geometry.data_offset(grain).unwrap(),
            )
            .unwrap();
    }

    fn checkpoint(&self, mut next: Choice, state: &State, pages: usize) -> Choice {
        let frames = self
            .format
            .encode_checkpoint(next, state, self.view)
            .unwrap();
        next.root = self.format.reference(next.root, &frames[0]);
        for (i, frame) in frames.iter().take(pages).enumerate() {
            self.file()
                .write_all_at(frame, address(next.root.slot + i as u64))
                .unwrap();
        }
        next
    }

    fn selector(&self, choice: Choice) -> (Frame, [u8; 32]) {
        let mut frame = [0; FRAME_BYTES];
        let token = choice
            .encode(&self.format.selector_key(&KEY), ID, &mut frame)
            .unwrap();
        (frame, token.tag())
    }

    fn set(&self, slot: usize, choice: Choice) {
        self.file()
            .write_all_at(&self.selector(choice).0, SELECTOR_OFFSETS[slot])
            .unwrap();
    }

    fn converge(&self, choice: Choice) {
        self.set(2, choice);
        self.file().sync_data().unwrap();
        self.set(0, choice);
        self.set(1, choice);
        self.file().sync_data().unwrap();
    }

    fn next(&self, slot: u64) -> Choice {
        Choice {
            generation: self.head.generation + 1,
            root: reference(slot, self.head.root.sequence + 3),
            predecessor: self.selector(self.head).1,
        }
    }

    fn edit(&self, first: usize, bodies: &[(u64, u8)], reclaim: Option<u64>) -> Edit {
        let mut replace = [None; 2];
        for (i, &(grain, byte)) in bodies.iter().enumerate() {
            replace[i] = Some(Replace {
                old: self.state.mappings[first + i],
                new: locator(grain, self.head.root.sequence + 1 + i as u64, byte),
            });
        }
        let retire = reclaim.map(|grain| {
            let row = self.state.allocations[grain as usize];
            Locator {
                grain,
                epoch: row.epoch,
                sequence: row.sequence,
                digest: [0; 32],
            }
        });
        Edit {
            first: first as u64,
            old_inode: self.state.inodes[usize::from(first == 2)],
            changed_ns: self.head.generation,
            replace,
            reclaim: [retire, None],
        }
    }

    fn delta(&self, mut candidate: Choice, previous: ArenaRef, edit: Edit) -> Choice {
        let mut frame = [0; FRAME_BYTES];
        candidate.root = self
            .format
            .encode_delta(candidate, previous, edit, &mut frame)
            .unwrap();
        self.file()
            .write_all_at(&frame, address(candidate.root.slot))
            .unwrap();
        candidate
    }

    fn advance(&mut self, slot: u64, first: usize, bodies: &[(u64, u8)], reclaim: Option<u64>) {
        let edit = self.edit(first, bodies, reclaim);
        let next = self.next(slot);
        for &(grain, byte) in bodies {
            self.body(grain, byte);
        }
        let after = self
            .format
            .apply(next, self.head.root, &self.state, self.view, edit)
            .unwrap();
        let next = if slot == BANK_PAGES as u64 {
            self.checkpoint(next, &after, 4)
        } else {
            self.delta(next, self.head.root, edit)
        };
        self.converge(next);
        self.head = next;
        self.state = after;
    }

    fn verify(
        &self,
        reader: &File,
        choice: Choice,
    ) -> Result<(State, Retained, Vec<u64>), SelectorError> {
        let mut visits = Vec::new();
        let frames = |slot| {
            visits.push(slot);
            io_read(reader, address(slot)).map_err(ImageError::Io)
        };
        let (state, view) = self
            .format
            .replay(choice, frames)
            .map_err(|error| match error {
                ImageError::Io(error) => SelectorError::Device(error),
                ImageError::Wire => SelectorError::UnverifiedClosure,
            })?;
        let mut body = vec![0; GRAIN_BYTES as usize];
        for (i, loc) in state.mappings.into_iter().chain(view.mappings).enumerate() {
            if i >= 3 && state.mappings.contains(&loc) {
                continue;
            }
            reader.read_exact_at(&mut body, self.geometry.data_offset(loc.grain).unwrap())?;
            if blake3::hash(&body).as_bytes() != &loc.digest {
                return Err(SelectorError::UnverifiedClosure);
            }
        }
        Ok((state, view, visits))
    }

    fn reopen(&self) -> Result<(Choice, State, Retained, Vec<u64>), SelectorError> {
        let reader = File::open(self.temp.path()).unwrap();
        let key = self.format.selector_key(&KEY);
        let mut recovered = None;
        let selected = Selector::new(&reader, &key, ID).recover(|choice| {
            recovered = Some(self.verify(&reader, choice)?);
            Ok(())
        })?;
        let (state, view, visits) = recovered.unwrap();
        Ok((selected.winner.choice(), state, view, visits))
    }

    fn expect(&self, head: Choice, live: [u8; 3], visits: &[u64]) {
        let (selected, state, view, observed) = self.reopen().unwrap();
        assert_eq!(selected, head);
        assert_eq!(observed, visits);
        assert_eq!(view, self.view);
        let reader = File::open(self.temp.path()).unwrap();
        let mut body = vec![0; GRAIN_BYTES as usize];
        for (loc, expected) in state
            .mappings
            .into_iter()
            .chain(view.mappings)
            .zip(live.into_iter().chain([b'A', b'B', b'C']))
        {
            reader
                .read_exact_at(&mut body, self.geometry.data_offset(loc.grain).unwrap())
                .unwrap();
            assert!(body.iter().all(|&b| b == expected));
        }
    }
}

impl From<Error> for ImageError {
    fn from(_: Error) -> Self {
        Self::Wire
    }
}

#[derive(Debug)]
enum ImageError {
    Io(io::Error),
    Wire,
}

#[test]
fn witness_only_keeps_both_old_grains_and_one_new_normal_selects_both() {
    let image = Image::new();
    let edit = image.edit(0, &[(3, b'X'), (4, b'Y')], None);
    image.body(3, b'X');
    image.body(4, b'Y');
    let next = image.delta(image.next(4), image.head.root, edit);
    image.set(2, next);
    image.file().sync_data().unwrap();
    image.expect(image.head, *b"ABC", &[0, 1, 2, 3, VIEW_SLOT]);
    for normal in 0..2 {
        image.set(normal, next);
        image.file().sync_data().unwrap();
        image.expect(next, *b"XYC", &[4, 0, 1, 2, 3, VIEW_SLOT]);
    }
    let zeros = [0; FRAME_BYTES];
    for slot in SELECTOR_OFFSETS.into_iter().take(2) {
        image.file().write_all_at(&zeros, slot).unwrap();
        image.expect(next, *b"XYC", &[4, 0, 1, 2, 3, VIEW_SLOT]);
    }
    image.body(4, b'Y' ^ 1);
    assert!(matches!(
        image.reopen(),
        Err(SelectorError::UnverifiedClosure)
    ));
}

#[test]
fn selected_torn_delta_refuses_without_falling_back() {
    let image = Image::new();
    let edit = image.edit(2, &[(3, b'X')], None);
    image.body(3, b'X');
    let next = image.delta(image.next(4), image.head.root, edit);
    image.set(2, next);
    image.set(0, next);
    image.file().write_all_at(&[0], address(4)).unwrap();
    assert!(matches!(
        image.reopen(),
        Err(SelectorError::UnverifiedClosure)
    ));
    image.set(0, image.head);
    image.expect(image.head, *b"ABC", &[0, 1, 2, 3, VIEW_SLOT]);
}

#[test]
fn valid_frame_from_another_attempt_cannot_extend_the_named_prefix() {
    let mut image = Image::new();
    image.advance(4, 2, &[(3, b'X')], None);
    let mut wrong = image.head.root;
    wrong.digest[0] ^= 1;
    let edit = image.edit(2, &[(4, b'Z')], None);
    image.body(4, b'Z');
    let next = image.delta(image.next(5), wrong, edit);
    image.set(2, next);
    image.expect(image.head, *b"ABX", &[4, 0, 1, 2, 3, VIEW_SLOT]);
    image.set(1, next);
    assert!(matches!(
        image.reopen(),
        Err(SelectorError::UnverifiedClosure)
    ));
}

#[test]
fn malformed_but_authenticated_edit_cannot_reclaim_retained_or_change_other_inode() {
    let mut image = Image::new();
    image.advance(4, 2, &[(3, b'X')], None);
    image.body(4, b'Y');
    for bad in 0..3 {
        let mut edit = image.edit(2, &[(4, b'Y')], None);
        match bad {
            0 => {
                let mut retained = image.view.mappings[2];
                retained.digest = [0; 32];
                edit.reclaim[0] = Some(retained);
            }
            1 => edit.old_inode.version += 1,
            _ => edit.replace[1] = edit.replace[0],
        }
        let next = image.delta(image.next(5), image.head.root, edit);
        image.set(2, next);
        image.set(0, next);
        assert!(
            matches!(image.reopen(), Err(SelectorError::UnverifiedClosure)),
            "edit {bad}"
        );
    }
}

#[test]
fn replay_needs_final_payloads_not_a_reused_intermediate_birth() {
    let mut image = Image::new();
    image.advance(4, 2, &[(3, b'X')], None);
    image.advance(5, 2, &[(4, b'Y')], None);
    image.advance(6, 0, &[(5, b'Z')], Some(3));
    image.advance(7, 1, &[(3, b'N')], None);
    image.expect(image.head, *b"ZNY", &[7, 6, 5, 4, 0, 1, 2, 3, VIEW_SLOT]);
    image
        .file()
        .write_all_at(&[0xff; FRAME_BYTES], address(8))
        .unwrap();
    image.expect(image.head, *b"ZNY", &[7, 6, 5, 4, 0, 1, 2, 3, VIEW_SLOT]);
    image.body(1, b'!');
    assert!(matches!(
        image.reopen(),
        Err(SelectorError::UnverifiedClosure)
    ));
}

#[test]
fn every_partial_bank_switch_preserves_old_or_refuses_selected_incomplete() {
    let mut image = Image::new();
    for slot in 4..=10 {
        image.advance(slot, 2, &[(slot, b'X')], None);
    }
    let old_visits = [10, 9, 8, 7, 6, 5, 4, 0, 1, 2, 3, VIEW_SLOT];
    let new_visits = [11, 12, 13, 14, VIEW_SLOT];
    let edit = image.edit(2, &[(20, b'Y')], None);
    let next = image.next(BANK_PAGES as u64);
    let after = image
        .format
        .apply(next, image.head.root, &image.state, image.view, edit)
        .unwrap();
    let frames = image
        .format
        .encode_checkpoint(next, &after, image.view)
        .unwrap();
    let (folded, encoded) = image
        .format
        .fold_edit(next, image.head.root, &image.state, image.view, edit)
        .unwrap();
    assert!(folded == after && encoded == frames);
    let next = Choice {
        root: image.format.reference(next.root, &encoded[0]),
        ..next
    };
    let frames = encoded;
    image.body(20, b'Y');
    let zeros = [0; FRAME_BYTES];
    for mask in 0..16 {
        for (i, frame) in frames.iter().enumerate() {
            let bytes = if mask & (1 << i) == 0 { &zeros } else { frame };
            image
                .file()
                .write_all_at(bytes, address(next.root.slot + i as u64))
                .unwrap();
        }
        image.set(0, image.head);
        image.set(2, next);
        image.file().sync_data().unwrap();
        image.expect(image.head, *b"ABX", &old_visits);
        image.set(0, next);
        image.file().sync_data().unwrap();
        if mask == 15 {
            image.expect(next, *b"ABY", &new_visits);
        } else {
            assert!(
                matches!(image.reopen(), Err(SelectorError::UnverifiedClosure)),
                "mask {mask:04b}"
            );
        }
    }
    image.converge(next);
    image.expect(next, *b"ABY", &new_visits);
}

#[test]
fn existing_publisher_converges_only_after_prepared_closure_verification() {
    let image = Image::new();
    let key = image.format.selector_key(&KEY);
    let check = |choice| image.verify(image.file(), choice).map(|_| ());
    let mut publisher = Selector::new(image.file(), &key, ID).repair(check).unwrap();
    assert!(matches!(
        Selector::new(image.file(), &KEY, ID).recover(|_| Ok(())),
        Err(SelectorError::Wire(_))
    ));
    let edit = image.edit(2, &[(3, b'X')], None);
    image.body(3, b'X');
    let next = image.delta(image.next(4), image.head.root, edit);
    publisher
        .publish(next, |choice| {
            image.expect(image.head, *b"ABC", &[0, 1, 2, 3, VIEW_SLOT]);
            check(choice)
        })
        .unwrap();
    image.expect(next, *b"ABX", &[4, 0, 1, 2, 3, VIEW_SLOT]);
}

#[test]
fn bad_staged_body_fences_actual_publisher_before_either_normal_moves() {
    let image = Image::new();
    let key = image.format.selector_key(&KEY);
    let check = |choice| image.verify(image.file(), choice).map(|_| ());
    let mut publisher = Selector::new(image.file(), &key, ID).repair(check).unwrap();
    let edit = image.edit(2, &[(3, b'X')], None);
    image.body(3, b'?');
    let next = image.delta(image.next(4), image.head.root, edit);
    assert!(matches!(
        publisher.publish(next, check),
        Err(SelectorError::UnverifiedClosure)
    ));
    assert!(matches!(publisher.head(), Err(SelectorError::Fenced)));
    for &offset in &SELECTOR_OFFSETS[..2] {
        assert_eq!(
            io_read(image.file(), offset).unwrap(),
            image.selector(image.head).0
        );
    }
    image.expect(image.head, *b"ABC", &[0, 1, 2, 3, VIEW_SLOT]);
}

#[test]
fn checkpoint_epoch_can_reset_sequence_without_losing_exact_allocations() {
    let mut image = Image::new();
    image.advance(4, 2, &[(3, b'X')], None);
    let key = image.format.selector_key(&KEY);
    let check = |choice| image.verify(image.file(), choice).map(|_| ());
    let mut publisher = Selector::new(image.file(), &key, ID).repair(check).unwrap();
    let next = Choice {
        root: ArenaRef {
            epoch: 2,
            ..reference(BANK_PAGES as u64, 0)
        },
        ..image.next(BANK_PAGES as u64)
    };
    let next = image.checkpoint(next, &image.state, 4);
    publisher.publish(next, check).unwrap();
    image.expect(next, *b"ABX", &[11, 12, 13, 14, VIEW_SLOT]);
    assert_eq!(image.reopen().unwrap().1, image.state);
    // This exercises the wire epoch change, not external exclusion or takeover.
}

#[test]
fn fold_edit_rejects_bad_predecessor_edit_and_destination() {
    let image = Image::new();
    let next = image.next(BANK_PAGES as u64);
    let edit = image.edit(2, &[(20, b'Y')], None);
    let fold = |next, state, edit| {
        image
            .format
            .fold_edit(next, image.head.root, state, image.view, edit)
    };
    let mut invalid_state = image.state.clone();
    // The edit overwrites this death with the same generation. Validating
    // only the result would accept a predecessor with a future death.
    invalid_state.allocations[2].death = next.generation;
    assert!(fold(next, &invalid_state, edit).is_err());
    let mut invalid_edit = edit;
    invalid_edit.old_inode.version += 1;
    assert!(fold(next, &image.state, invalid_edit).is_err());
    let mut invalid_edit = edit;
    invalid_edit.replace[0].as_mut().unwrap().new.grain = 0;
    assert!(fold(next, &image.state, invalid_edit).is_err());
    let mut invalid_next = next;
    invalid_next.root.slot += 1;
    assert!(fold(invalid_next, &image.state, edit).is_err());
}
