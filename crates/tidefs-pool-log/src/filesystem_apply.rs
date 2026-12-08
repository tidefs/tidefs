// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Deterministic authority and rename projection from the committed prefix.
use crate::{Decision, Domain};
use std::{collections::BTreeMap, io, num::NonZeroU64 as Nz};
use tidefs_canonical_frame::namespace_wire::valid_name;
use tidefs_delegation_rpc::{
    authority::{LogPosition, Reservations, WriteOutcome, WriteStatus},
    Access, Scope,
};
use tidefs_local_member::{
    FilesystemApplyCursor, FilesystemRenameStamp, FilesystemVoterMember, RenameMode,
};

const MAGIC: &[u8; 8] = b"TFSRENA1";
const HEADER: usize = 180;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    holder: [u8; 16],
    incarnation: Nz,
    grant: Nz,
    operation: Nz,
    leaf: [u8; 32],
}

pub(super) struct Rename<'a> {
    key: Key,
    before: [u8; 32],
    after: [u8; 32],
    from: &'a [u8],
    to: &'a [u8],
}

impl<'a> Rename<'a> {
    pub(super) fn decode(domain: &Domain, bytes: &'a [u8]) -> Option<Self> {
        if !domain.filesystem
            || bytes.len() < HEADER
            || bytes.get(..8)? != MAGIC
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
        let n = usize::from(u16::from_le_bytes(bytes[176..178].try_into().ok()?));
        let m = usize::from(u16::from_le_bytes(bytes[178..180].try_into().ok()?));
        if bytes.len() != HEADER + n + m
            || before == after
            || before == [0; 32]
            || after == [0; 32]
            || key.leaf == [0; 32]
        {
            return None;
        }
        let (from, to) = bytes[HEADER..].split_at(n);
        valid_name(from).ok()?;
        valid_name(to).ok()?;
        (from != to).then_some(Self {
            key,
            before,
            after,
            from,
            to,
        })
    }
}

pub(crate) struct RenameRequest<'a> {
    pub scope: Scope,
    pub leaf: &'a [u8],
    pub grant: Nz,
    pub operation: Nz,
    pub before: [u8; 32],
    pub from: &'a [u8],
    pub to: &'a [u8],
}

impl RenameRequest<'_> {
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
        let mut b = MAGIC.to_vec();
        b.extend(self.scope.pool);
        b.extend(self.scope.dataset);
        b.extend(self.scope.holder);
        for n in [self.scope.incarnation, self.grant, self.operation] {
            b.extend(n.get().to_le_bytes());
        }
        b.extend(self.key().leaf);
        b.extend(self.before);
        b.extend(after);
        b.extend((self.from.len() as u16).to_le_bytes());
        b.extend((self.to.len() as u16).to_le_bytes());
        b.extend(self.from);
        b.extend(self.to);
        b
    }
}

fn request_digest(domain: &Domain, record: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("TideFS filesystem rename request");
    h.update(&domain.root);
    h.update(&record[..144]);
    h.update(&record[176..]);
    *h.finalize().as_bytes()
}

struct ResultRow {
    record: [u8; 32],
    request: [u8; 32],
    outcome: WriteOutcome,
}

pub(crate) enum RenameAdmission {
    Prior(WriteOutcome),
    Propose(Vec<u8>),
}

pub(super) struct Projection {
    pub cursor: FilesystemApplyCursor,
    results: BTreeMap<Key, ResultRow>,
}

impl Projection {
    pub(super) fn new(seed: [u8; 32]) -> Self {
        Self {
            cursor: FilesystemApplyCursor::from_seed(seed),
            results: BTreeMap::new(),
        }
    }

    pub(super) fn admit(
        &self,
        domain: &Domain,
        authority: &Reservations,
        member: &FilesystemVoterMember,
        req: RenameRequest<'_>,
    ) -> io::Result<RenameAdmission> {
        use io::ErrorKind::{
            AlreadyExists, InvalidInput, NotFound, PermissionDenied, Unsupported, WouldBlock,
        };
        if !domain.filesystem
            || (req.scope.pool, req.scope.dataset) != (domain.pool, domain.dataset)
            || valid_name(req.from).is_err()
            || valid_name(req.to).is_err()
            || req.before == [0; 32]
        {
            return Err(InvalidInput.into());
        }
        if let Some(saved) = self.results.get(&req.key()) {
            if saved.request != request_digest(domain, &req.record([0; 32])) {
                return Err(AlreadyExists.into());
            }
            return Ok(RenameAdmission::Prior(saved.outcome));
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
        let after = member
            .plan_committed_rename(req.from, req.to, RenameMode::Replace)
            .map_err(|e| match e {
                tidefs_local_member::Error::NameNotFound => NotFound.into(),
                other => io::Error::other(other),
            })?
            .ok_or(Unsupported)?;
        let record = req.record(after);
        if Rename::decode(domain, &record).is_none() {
            return Err(InvalidInput.into());
        }
        Ok(RenameAdmission::Propose(record))
    }

    pub(super) fn apply(
        &mut self,
        domain: &Domain,
        authority: &Reservations,
        pos: LogPosition,
        raw: &[u8],
        member: Option<&mut FilesystemVoterMember>,
    ) -> io::Result<Decision> {
        let r = Rename::decode(domain, raw).ok_or(io::ErrorKind::InvalidData)?;
        let mut h = blake3::Hasher::new_derive_key("TideFS committed filesystem rename");
        h.update(&domain.root);
        h.update(raw);
        let digest = *h.finalize().as_bytes();
        let mut outcome = WriteOutcome {
            index: pos.index,
            root: self.cursor.root(),
            count: 0,
            status: WriteStatus::Closed,
        };
        if let Some(old) = self.results.get(&r.key) {
            if old.record == digest {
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
            } else {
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
                        member
                            .apply_committed_rename(stamp, r.from, r.to, RenameMode::Replace)
                            .map_err(io::Error::other)?;
                    }
                }
                self.cursor = next;
                outcome.root = next.root();
                outcome.count = 1;
                outcome.status = WriteStatus::Written;
            }
        }
        self.results.insert(
            r.key,
            ResultRow {
                record: digest,
                request: request_digest(domain, raw),
                outcome,
            },
        );
        Ok(Decision::Write(outcome))
    }
}
