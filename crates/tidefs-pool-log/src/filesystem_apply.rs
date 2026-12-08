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

pub(super) struct Projection {
    pub cursor: FilesystemApplyCursor,
    results: BTreeMap<Key, ([u8; 32], WriteOutcome)>,
}

impl Projection {
    pub(super) fn new(seed: [u8; 32]) -> Self {
        Self {
            cursor: FilesystemApplyCursor::from_seed(seed),
            results: BTreeMap::new(),
        }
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
        if let Some((old, receipt)) = self.results.get(&r.key) {
            if old == &digest {
                return Ok(Decision::Write(*receipt));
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
        self.results.insert(r.key, (digest, outcome));
        Ok(Decision::Write(outcome))
    }
}
