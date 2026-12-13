// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Deterministic authority and filesystem edit projection from the committed prefix.
use crate::{Decision, Domain};
use std::{collections::BTreeMap, io, num::NonZeroU64 as Nz};
use tidefs_canonical_frame::namespace_wire::valid_name;
use tidefs_delegation_rpc::{
    authority::{LogPosition, Reservations, WriteOutcome, WriteStatus},
    Access, Scope,
};
use tidefs_local_member::{
    FileEdit, FilesystemApplyCursor, FilesystemRenameStamp, FilesystemVoterMember, RenameMode,
};

const SIZE_MAGIC: &[u8; 8] = b"TFSSIZE1";
const WRITE_MAGIC: &[u8; 8] = b"TFSWRIT1";
const MAGIC: &[u8; 8] = b"TFSRENA1";
// A rename pruning the last link also stages a new inode table. Preserve
// that charge when projecting the prefix without opening predecessor roots.
const PRUNE: &[u8; 8] = b"DFSRENA1";
// A refusal occupies a durable operation slot without a successful edit
// cursor. Keep earlier records and receipts byte-for-byte compatible.
const NO_SPACE_RENAME: &[u8; 8] = b"NFSRENA1";
const NO_SPACE_WRITE: &[u8; 8] = b"NFSWRIT1";
const NO_SPACE_SIZE: &[u8; 8] = b"NFSSIZE1";
const HEADER: usize = 180;
const WRITE_HEADER: usize = 192;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit<'a> {
    Rename(&'a [u8], &'a [u8]),
    Resize {
        inode: Nz,
        size: u64,
    },
    Overwrite {
        inode: Nz,
        offset: u64,
        bytes: &'a [u8],
    },
}

impl Edit<'_> {
    pub(crate) fn valid(self) -> bool {
        match self {
            Self::Rename(from, to) => {
                from != to && valid_name(from).is_ok() && valid_name(to).is_ok()
            }
            Self::Resize { inode, size } => {
                inode != Nz::MIN && size <= tidefs_canonical_frame::MAX_PAYLOAD as u64
            }
            Self::Overwrite {
                inode,
                offset,
                bytes,
            } => {
                inode != Nz::MIN
                    && !bytes.is_empty()
                    && offset
                        .checked_add(bytes.len() as u64)
                        .is_some_and(|end| end <= tidefs_canonical_frame::MAX_PAYLOAD as u64)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    holder: [u8; 16],
    incarnation: Nz,
    grant: Nz,
    operation: Nz,
    leaf: [u8; 32],
}

pub(super) struct RecordEdit<'a> {
    key: Key,
    before: [u8; 32],
    after: [u8; 32],
    edit: Edit<'a>,
    no_space: bool,
    frames: u64,
}

impl<'a> RecordEdit<'a> {
    fn digest(&self, domain: &Domain, raw: &[u8]) -> [u8; 32] {
        // Preserve the digest of already published rename cursors.
        let mut h = blake3::Hasher::new_derive_key(match self.edit {
            Edit::Rename(..) => "TideFS committed filesystem rename",
            Edit::Overwrite { .. } => "TideFS committed filesystem overwrite",
            Edit::Resize { .. } => "TideFS committed filesystem resize",
        });
        h.update(&domain.root);
        h.update(raw);
        *h.finalize().as_bytes()
    }

    fn publish(
        &self,
        member: &mut FilesystemVoterMember,
        stamp: FilesystemRenameStamp,
    ) -> io::Result<()> {
        match self.edit {
            Edit::Rename(from, to) => {
                member.apply_committed_rename(stamp, from, to, RenameMode::Replace, self.frames)
            }
            Edit::Resize { inode, size } => {
                member.apply_committed_file_edit(stamp, inode, FileEdit::Resize { size })
            }
            Edit::Overwrite {
                inode,
                offset,
                bytes,
            } => member.apply_committed_file_edit(stamp, inode, FileEdit::Write { offset, bytes }),
        }
        .map_err(io::Error::other)?;
        Ok(())
    }

    pub(super) fn decode(domain: &Domain, bytes: &'a [u8]) -> Option<Self> {
        if !domain.filesystem
            || bytes.len() < HEADER
            || bytes[8..24] != domain.pool
            || bytes[24..40] != domain.dataset
        {
            return None;
        }
        let number = |at| Nz::new(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()));
        let key = Key {
            holder: bytes[40..56].try_into().ok()?,
            incarnation: number(56)?,
            grant: number(64)?,
            operation: number(72)?,
            leaf: bytes[80..112].try_into().ok()?,
        };
        let before = bytes[112..144].try_into().ok()?;
        let after = bytes[144..176].try_into().ok()?;
        if before == [0; 32] || after == [0; 32] || key.leaf == [0; 32] {
            return None;
        }
        let magic = bytes.get(..8)?;
        let no_space = [NO_SPACE_RENAME.as_slice(), NO_SPACE_WRITE, NO_SPACE_SIZE].contains(&magic);
        if no_space && after != before {
            return None;
        }
        let edit = match magic {
            _ if ((magic == MAGIC || magic == PRUNE) && before != after)
                || magic == NO_SPACE_RENAME =>
            {
                let a = usize::from(u16::from_le_bytes(bytes[176..178].try_into().ok()?));
                let b = usize::from(u16::from_le_bytes(bytes[178..180].try_into().ok()?));
                if bytes.len() != HEADER + a + b {
                    return None;
                }
                let (from, to) = bytes[HEADER..].split_at(a);
                Edit::Rename(from, to)
            }
            _ if (magic == SIZE_MAGIC || magic == NO_SPACE_SIZE) && bytes.len() == WRITE_HEADER => Edit::Resize {
                inode: number(176)?,
                size: u64::from_le_bytes(bytes[184..192].try_into().ok()?),
            },
            _ if (magic == WRITE_MAGIC || magic == NO_SPACE_WRITE) && bytes.len() > WRITE_HEADER => Edit::Overwrite {
                inode: number(176)?,
                offset: u64::from_le_bytes(bytes[184..192].try_into().ok()?),
                bytes: &bytes[WRITE_HEADER..],
            },
            _ => return None,
        };
        edit.valid().then_some(Self {
            key,
            before,
            after,
            edit,
            no_space,
            frames: match edit {
                Edit::Rename(..) => FilesystemVoterMember::rename_frames(magic == PRUNE),
                Edit::Resize { .. } | Edit::Overwrite { .. } => {
                    FilesystemVoterMember::FILE_EDIT_FRAMES
                }
            },
        })
    }
}

pub(crate) struct EditRequest<'a> {
    pub scope: Scope,
    pub leaf: &'a [u8],
    pub grant: Nz,
    pub operation: Nz,
    pub before: [u8; 32],
    pub edit: Edit<'a>,
}

impl EditRequest<'_> {
    fn key(&self) -> Key {
        Key {
            holder: self.scope.holder,
            incarnation: self.scope.incarnation,
            grant: self.grant,
            operation: self.operation,
            leaf: *blake3::hash(self.leaf).as_bytes(),
        }
    }

    fn record(&self, after: [u8; 32]) -> Vec<u8> {
        let mut b = match self.edit {
            Edit::Rename(..) => MAGIC,
            Edit::Overwrite { .. } => WRITE_MAGIC,
            Edit::Resize { .. } => SIZE_MAGIC,
        }
        .to_vec();
        b.extend(self.scope.pool);
        b.extend(self.scope.dataset);
        b.extend(self.scope.holder);
        for n in [self.scope.incarnation, self.grant, self.operation] {
            b.extend(n.get().to_le_bytes());
        }
        b.extend(self.key().leaf);
        b.extend(self.before);
        b.extend(after);
        match self.edit {
            Edit::Rename(from, to) => {
                b.extend((from.len() as u16).to_le_bytes());
                b.extend((to.len() as u16).to_le_bytes());
                b.extend(from);
                b.extend(to);
            }
            Edit::Resize { inode, size } => {
                b.extend(inode.get().to_le_bytes());
                b.extend(size.to_le_bytes());
            }
            Edit::Overwrite {
                inode,
                offset,
                bytes,
            } => {
                b.extend(inode.get().to_le_bytes());
                b.extend(offset.to_le_bytes());
                b.extend(bytes);
            }
        }
        b
    }
}

fn request_digest(domain: &Domain, record: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("TideFS filesystem edit request");
    h.update(&domain.root);
    // Match the request, not the leader's choice to apply or refuse it.
    h.update(b"T");
    h.update(&record[1..144]);
    h.update(&record[176..]);
    *h.finalize().as_bytes()
}

struct ResultRow {
    record: [u8; 32],
    request: [u8; 32],
    outcome: WriteOutcome,
}

pub(crate) enum EditAdmission {
    Prior(WriteOutcome),
    Propose(Vec<u8>),
}

pub(super) struct Projection {
    pub cursor: FilesystemApplyCursor,
    pub(super) limit: u64,
    pub(super) charged: u64,
    results: BTreeMap<Key, ResultRow>,
}

impl Projection {
    pub(super) fn new(seed: [u8; 32]) -> Self {
        Self {
            cursor: FilesystemApplyCursor::from_seed(seed),
            limit: 0,
            charged: 0,
            results: BTreeMap::new(),
        }
    }

    fn charge_after(&self, frames: u64) -> Option<u64> {
        self.charged.checked_add(frames).filter(|&n| n <= self.limit)
    }

    pub(super) fn admit(
        &self,
        domain: &Domain,
        authority: &Reservations,
        member: &FilesystemVoterMember,
        req: EditRequest<'_>,
    ) -> io::Result<EditAdmission> {
        use io::ErrorKind::{
            AlreadyExists, InvalidInput, NotFound, PermissionDenied, Unsupported, WouldBlock,
        };
        if !domain.filesystem
            || (req.scope.pool, req.scope.dataset) != (domain.pool, domain.dataset)
            || !req.edit.valid()
            || req.before == [0; 32]
        {
            return Err(InvalidInput.into());
        }
        if let Some(saved) = self.results.get(&req.key()) {
            if saved.request != request_digest(domain, &req.record([0; 32])) {
                return Err(AlreadyExists.into());
            }
            return Ok(EditAdmission::Prior(saved.outcome));
        }
        if !authority
            .open_leaf(req.scope, req.grant, Access::Write)
            .is_some_and(|cert| cert.as_ref() == req.leaf)
        {
            return Err(PermissionDenied.into());
        }
        if req.before != self.cursor.root() || member.cursor() != self.cursor {
            return Err(WouldBlock.into());
        }
        let (after, frames) = match req.edit {
            Edit::Rename(from, to) => member
                .plan_committed_rename(from, to, RenameMode::Replace)
                .map_err(|e| match e {
                    tidefs_local_member::Error::NameNotFound => NotFound.into(),
                    other => io::Error::other(other),
                })?
                .ok_or(Unsupported)?,
            Edit::Overwrite {
                inode,
                offset,
                bytes,
            } => member
                .plan_committed_file_edit(inode, FileEdit::Write { offset, bytes })
                .map_err(io::Error::other)?,
            Edit::Resize { inode, size } => member
                .plan_committed_file_edit(inode, FileEdit::Resize { size })
                .map_err(io::Error::other)?,
        };
        let space = if self.charge_after(frames).is_none() {
            Err(tidefs_local_member::Error::NoSpace)
        } else {
            member.check_edit_space(frames)
        };
        let record = match space {
            Ok(()) => {
                let mut record = req.record(after);
                if matches!(req.edit, Edit::Rename(..))
                    && frames == FilesystemVoterMember::rename_frames(true)
                {
                    record[..8].copy_from_slice(PRUNE);
                }
                record
            }
            Err(tidefs_local_member::Error::NoSpace) => {
                let mut refusal = req.record(req.before);
                refusal[0] = b'N';
                refusal
            }
            Err(error) => return Err(io::Error::other(error)),
        };
        if RecordEdit::decode(domain, &record).is_none_or(|r| !r.no_space && r.frames != frames) {
            return Err(InvalidInput.into());
        }
        Ok(EditAdmission::Propose(record))
    }

    // Do not re-evaluate authority at the final position. A later handback
    // may have closed the grant, and a retry may report the original success.
    pub(super) fn publish_projected(
        &self,
        domain: &Domain,
        member: &mut FilesystemVoterMember,
        entry: &crate::E,
    ) -> io::Result<()> {
        let openraft::EntryPayload::Normal(record) = &entry.payload else {
            return Ok(());
        };
        let Some(r) = RecordEdit::decode(domain, &record.payload) else {
            return Ok(());
        };
        let saved = self.results.get(&r.key).ok_or(io::ErrorKind::InvalidData)?;
        let id = entry.log_id;
        if saved.outcome.index.get() != id.index || saved.outcome.status != WriteStatus::Written {
            return Ok(());
        }
        if saved.record != r.digest(domain, &record.payload) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        r.publish(
            member,
            FilesystemRenameStamp {
                index: id.index,
                term: id.leader_id.term,
                entry: saved.record,
                before: r.before,
                after: r.after,
            },
        )
    }

    pub(super) fn apply(
        &mut self,
        domain: &Domain,
        authority: &Reservations,
        pos: LogPosition,
        raw: &[u8],
        member: Option<&mut FilesystemVoterMember>,
    ) -> io::Result<Decision> {
        let r = RecordEdit::decode(domain, raw).ok_or(io::ErrorKind::InvalidData)?;
        let digest = r.digest(domain, raw);
        let mut outcome = WriteOutcome {
            index: pos.index,
            root: self.cursor.root(),
            count: 0,
            status: WriteStatus::Closed,
        };
        let request = request_digest(domain, raw);
        if let Some(old) = self.results.get(&r.key) {
            if old.record == digest
                || (old.request == request
                    && (r.no_space || old.outcome.status == WriteStatus::NoSpace))
            {
                return Ok(Decision::Write(old.outcome));
            }
            outcome.status = WriteStatus::Conflict;
            return Ok(Decision::Write(outcome));
        }
        let scope = Scope {
            pool: domain.pool,
            dataset: domain.dataset,
            holder: r.key.holder,
            incarnation: r.key.incarnation,
        };
        if authority
            .open_leaf(scope, r.key.grant, Access::Write)
            .is_some_and(|leaf| blake3::hash(leaf).as_bytes() == &r.key.leaf)
        {
            if r.before != self.cursor.root() {
                outcome.status = WriteStatus::WrongRoot;
            } else if r.no_space {
                outcome.status = WriteStatus::NoSpace;
            } else {
                let charged = self.charge_after(r.frames).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "edit exceeds enrolled append limit",
                    )
                })?;
                let stamp = FilesystemRenameStamp {
                    index: pos.index.get(),
                    term: pos.term.get(),
                    entry: digest,
                    before: r.before,
                    after: r.after,
                };
                let next = self.cursor.advance(stamp).map_err(io::Error::other)?;
                if let Some(member) = member {
                    if member.cursor().count() < next.count() {
                        if member.cursor() != self.cursor {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        r.publish(member, stamp)?;
                    }
                }
                self.charged = charged;
                self.cursor = next;
                outcome.root = next.root();
                outcome.count = match r.edit {
                    Edit::Rename(..) | Edit::Resize { .. } => 1,
                    Edit::Overwrite { bytes, .. } => bytes.len() as u32,
                };
                outcome.status = WriteStatus::Written;
            }
        }
        self.results.insert(
            r.key,
            ResultRow {
                record: digest,
                request,
                outcome,
            },
        );
        Ok(Decision::Write(outcome))
    }
}
