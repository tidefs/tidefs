// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Private fixture interpreter. Neither the production importer nor the
//! production host lane can read this stamp as a Pool label.

use super::{
    acquire_import_lock, hex_uuid, host, lock_import_directory, lock_import_record, refusal,
    release_import_lock, ImportClaim, ImportError, Result,
};
use rustix::fs::FlockOperation;
use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};
use tidefs_canonical_frame::{
    overwrite_arena::{
        compact::{Format, Retained, State},
        Choice, Geometry, Identity, Selection, DATA_START, GRAIN_BYTES,
    },
    DatasetId, FRAME_BYTES,
};
use tidefs_local_member::overwrite_selector::{Error as SelectorError, Selector};

use tidefs_canonical_frame::overwrite_arena::{
    compact::{Frame, BANK_PAGES, CHECKPOINT_PAGES},
    ArenaRef,
};
use tidefs_local_member::overwrite_selector::Publisher;

const MAGIC: &[u8; 8] = b"TIDQACP1";
const STAMP_BYTES: u64 = FRAME_BYTES as u64;
const STAMP_RESERVE: u64 = 256 * 1024;

fn stamp(magic: &[u8; 8], identity: Identity, dataset: DatasetId, len: u64) -> [u8; FRAME_BYTES] {
    let mut frame = [0; FRAME_BYTES];
    frame[..8].copy_from_slice(magic);
    frame[8..24].copy_from_slice(&identity.pool);
    frame[24..40].copy_from_slice(&identity.member);
    frame[40..56].copy_from_slice(&dataset.0);
    frame[56..64].copy_from_slice(&len.to_le_bytes());
    let digest = blake3::hash(&frame[..FRAME_BYTES - 32]);
    frame[FRAME_BYTES - 32..].copy_from_slice(digest.as_bytes());
    frame
}

pub(super) fn inspect_stamp(
    member: &File,
    identity: Identity,
) -> io::Result<(DatasetId, Geometry)> {
    inspect_layout(member, identity, MAGIC)
}

fn inspect_layout(
    member: &File,
    identity: Identity,
    magic: &[u8; 8],
) -> io::Result<(DatasetId, Geometry)> {
    let invalid = || io::Error::other("not the exact disposable compact member");
    let meta = member.metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    let len = meta.len();
    let geometry = Geometry::from_member_bytes(len, STAMP_RESERVE).ok_or_else(invalid)?;
    if DATA_START + geometry.grains() * GRAIN_BYTES + STAMP_RESERVE != len {
        return Err(invalid());
    }
    let mut first = [0; FRAME_BYTES];
    let mut last = [0; FRAME_BYTES];
    member.read_exact_at(&mut first, 0)?;
    member.read_exact_at(&mut last, len - STAMP_BYTES)?;
    let dataset = DatasetId(first[40..56].try_into().unwrap());
    if first != last || first != stamp(magic, identity, dataset, len) {
        return Err(invalid());
    }
    Format::new(identity, dataset, geometry.grains() as usize).map_err(|_| invalid())?;
    Ok((dataset, geometry))
}

struct Member {
    file: File,
    record: File,
    locks: PathBuf,
    identity: Identity,
    dataset: DatasetId,
    geometry: Geometry,
    format: Format,
    attempted: bool,
}

#[cfg(test)]
fn admit(path: &Path, locks: &Path, identity: Identity) -> Result<Member> {
    open_claim(path, locks, identity, true)
}

fn open_claim(path: &Path, locks: &Path, identity: Identity, writable: bool) -> Result<Member> {
    open_layout(path, locks, identity, writable, MAGIC)
}

fn open_layout(
    path: &Path,
    locks: &Path,
    identity: Identity,
    writable: bool,
    magic: &[u8; 8],
) -> Result<Member> {
    let file = OpenOptions::new()
        .read(true)
        .write(writable)
        .open(path)
        .map_err(compact_io)?;
    let (dataset, geometry) = inspect_layout(&file, identity, magic).map_err(compact_io)?;
    let format = Format::new(identity, dataset, geometry.grains() as usize)
        .map_err(|e| refusal(format!("compact fixture: {e:?}")))?;
    let record = acquire_import_lock(
        &locks.join(hex_uuid(&identity.pool)),
        identity.pool,
        ImportClaim::Ordinary,
    )?;
    if inspect_layout(&file, identity, magic).ok() != Some((dataset, geometry)) {
        release_import_lock(locks, &identity.pool)?;
        return Err(refusal("compact member changed during import admission"));
    }
    Ok(Member {
        file,
        record,
        locks: locks.into(),
        identity,
        dataset,
        geometry,
        format,
        attempted: false,
    })
}

fn compact_io(error: io::Error) -> ImportError {
    refusal(format!("compact fixture: {error}"))
}

struct CodecError(SelectorError);
impl From<tidefs_canonical_frame::overwrite_arena::compact::Error> for CodecError {
    fn from(_: tidefs_canonical_frame::overwrite_arena::compact::Error) -> Self {
        Self(SelectorError::UnverifiedClosure)
    }
}

impl Member {
    fn guard(&self, mode: FlockOperation) -> Result<File> {
        let _dir = lock_import_directory(&self.locks)?;
        let path = self.locks.join(hex_uuid(&self.identity.pool));
        let current = File::open(&path).map_err(compact_io)?;
        let recorded = self.record.metadata().map_err(compact_io)?;
        let opened = current.metadata().map_err(compact_io)?;
        if (opened.dev(), opened.ino()) != (recorded.dev(), recorded.ino()) {
            return Err(refusal("compact import record replaced"));
        }
        lock_import_record(&current, &path, self.identity.pool, mode)?;
        Ok(current)
    }

    fn verify_metadata(
        file: &File,
        format: Format,
        choice: Choice,
    ) -> std::result::Result<(State, Retained), SelectorError> {
        format
            .replay(choice, |slot| {
                let mut frame = [0; FRAME_BYTES];
                let offset = Geometry::page_offset(slot)
                    .ok_or(CodecError(SelectorError::UnverifiedClosure))?;
                file.read_exact_at(&mut frame, offset)
                    .map_err(|e| CodecError(e.into()))?;
                Ok::<_, CodecError>(frame)
            })
            .map_err(|e| e.0)
    }

    fn verify(&self, choice: Choice) -> std::result::Result<(State, Retained), SelectorError> {
        let (state, view) = Self::verify_metadata(&self.file, self.format, choice)?;
        let mut bytes = vec![0; GRAIN_BYTES as usize];
        for (i, loc) in state.mappings.into_iter().chain(view.mappings).enumerate() {
            if i >= 3 && state.mappings.contains(&loc) {
                continue;
            }
            let offset = self
                .geometry
                .data_offset(loc.grain)
                .ok_or(SelectorError::UnverifiedClosure)?;
            self.file.read_exact_at(&mut bytes, offset)?;
            if blake3::hash(&bytes).as_bytes() != &loc.digest {
                return Err(SelectorError::UnverifiedClosure);
            }
        }
        Ok((state, view))
    }

    fn recover(&self, key: &[u8; 32]) -> Result<(Selection, State, Retained)> {
        let key = self.format.selector_key(key);
        let mut checked = None;
        let selected = Selector::new(&self.file, &key, self.identity)
            .recover(|choice| {
                checked = Some(self.verify(choice)?);
                Ok(())
            })
            .map_err(|e| refusal(format!("compact selection: {e:?}")))?;
        let (state, view) = checked.expect("selected closure was verified");
        Ok((selected, state, view))
    }

    #[cfg(test)]
    fn begin_epoch(&mut self, user_key: &[u8; 32]) -> Result<Choice> {
        self.acquire_epoch(user_key)
            .map(|(choice, _, _, _, _)| choice)
    }

    fn acquire_epoch(
        &mut self,
        user_key: &[u8; 32],
    ) -> Result<(
        Choice,
        Publisher,
        State,
        Retained,
        Box<[Frame; CHECKPOINT_PAGES]>,
    )> {
        if self.attempted {
            return Err(refusal("compact epoch handoff already attempted"));
        }
        let _drained = self.guard(FlockOperation::NonBlockingLockExclusive)?;
        if inspect_stamp(&self.file, self.identity).map_err(compact_io)?
            != (self.dataset, self.geometry)
        {
            return Err(refusal("compact member changed before handoff"));
        }
        self.attempted = true;
        let key = self.format.selector_key(user_key);
        let mut checked = None;
        let context = |e| refusal(format!("compact handoff: {e:?}"));
        let mut publisher = Selector::new(&self.file, &key, self.identity)
            .repair(|choice| {
                checked = Some(self.verify(choice)?);
                Ok(())
            })
            .map_err(context)?;
        let (state, view) = checked.expect("repair verified the selected closure");
        let old = publisher.head().map_err(context)?;
        let prior = old.choice();
        let slot = if prior.root.slot < BANK_PAGES as u64 {
            BANK_PAGES as u64
        } else {
            0
        };
        let generation = prior
            .generation
            .checked_add(1)
            .ok_or_else(|| refusal("compact generation exhausted"))?;
        let epoch = prior
            .root
            .epoch
            .checked_add(1)
            .ok_or_else(|| refusal("compact epoch exhausted"))?;
        let mut next = Choice {
            generation,
            predecessor: old.tag(),
            root: ArenaRef {
                slot,
                epoch,
                sequence: 0,
                digest: [0; 32],
            },
        };
        let frames = Box::new(
            self.format
                .encode_checkpoint(next, &state, view)
                .map_err(|e| refusal(format!("compact handoff encoding: {e:?}")))?,
        );
        next.root = self.format.reference(next.root, &frames[0]);
        for (page, frame) in frames.iter().enumerate() {
            let offset =
                Geometry::page_offset(slot + page as u64).expect("fixed compact bank page");
            self.file.write_all_at(frame, offset).map_err(compact_io)?;
        }
        publisher
            .publish(next, |choice| {
                let (verified, retained) = self.verify(choice)?;
                if verified != state || retained != view {
                    return Err(SelectorError::UnverifiedClosure);
                }
                Ok(())
            })
            .map_err(context)?;
        Ok((next, publisher, state, view, frames))
    }

    fn finish(self) -> Result<()> {
        let _drained = self.guard(FlockOperation::NonBlockingLockExclusive)?;
        release_import_lock(&self.locks, &self.identity.pool)
    }
}

/// Verify selected metadata on a quiescent disposable image without taking
/// import ownership, repairing copies, or selecting an epoch. This is not a
/// concurrent snapshot API or a substitute for cold payload verification.
#[cfg(feature = "compact-arena-qa")]
pub fn census(
    path: &Path,
    identity: Identity,
    dataset: DatasetId,
    key: &[u8; 32],
) -> Result<[u64; 8]> {
    let file = File::open(path).map_err(compact_io)?;
    let (observed, geometry) = inspect_stamp(&file, identity).map_err(compact_io)?;
    if observed != dataset {
        return Err(refusal("compact census dataset differs"));
    }
    let format = Format::new(identity, dataset, geometry.grains() as usize)
        .map_err(|error| refusal(format!("compact census format: {error:?}")))?;
    let key = format.selector_key(key);
    let mut closure = None;
    let selection = Selector::new(&file, &key, identity)
        .recover(|choice| {
            closure = Some(Member::verify_metadata(&file, format, choice)?);
            Ok(())
        })
        .map_err(|error| refusal(format!("compact census selection: {error:?}")))?;
    if selection.repair_mask != 0 {
        return Err(refusal("compact census requires converged selector copies"));
    }
    let (state, view) = closure.expect("verified selected metadata");
    let mut free = 0;
    let mut live = 0;
    let mut retired = 0;
    let mut pinned = 0;
    for row in &state.allocations[..geometry.grains() as usize] {
        if *row == Default::default() {
            free += 1;
        } else if row.death == 0 {
            live += 1;
        } else {
            retired += 1;
            pinned += u64::from(row.introduced <= view.generation && view.generation < row.death);
        }
    }
    Ok([
        selection.winner.choice().generation,
        geometry.grains(),
        live,
        free,
        retired,
        pinned,
        state.inodes[0].version,
        state.inodes[1].version,
    ])
}

mod fixture;
#[cfg(feature = "compact-arena-qa")]
mod inline;
#[cfg(feature = "compact-arena-qa")]
pub use inline::{
    create as create_inline_fixture, fold as fold_inline_fixture,
    recover as recover_inline_fixture, submit as submit_inline_fixture,
};
#[cfg(test)]
mod tests;

#[cfg(feature = "compact-arena-qa")]
mod mount_read;
#[cfg(feature = "compact-arena-qa")]
pub use fixture::create as create_fixture;
#[cfg(feature = "compact-arena-qa")]
pub use mount_read::{parse_id, serve_lane, MountedRead, ReadResult, Reader};
#[cfg(feature = "compact-arena-qa")]
mod mount_write;
#[cfg(feature = "compact-arena-qa")]
pub use mount_write::{
    Completed, MountedWrite, Placement, Publication, WriteResult, MAX_WRITE_FLIGHTS,
};
