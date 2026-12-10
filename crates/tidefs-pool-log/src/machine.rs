// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use openraft::{
    storage::RaftStateMachine, EntryPayload, ErrorVerb, OptionalSend,
    RaftSnapshotBuilder, Snapshot, SnapshotMeta, StoredMembership,
};
use std::{
    num::NonZeroU64 as Nz,
    sync::{Arc, Mutex},
};
use tidefs_delegation_rpc::authority::{LogPosition, Reservations};
type Members = StoredMembership<u64, LogNode>;
struct Applied {
    domain: Domain,
    last: Option<Id>,
    members: Members,
    learner_admission: Option<Id>,
    table: Reservations,
    volume: Option<volume::Volume>,
    filesystem: Option<filesystem_apply::Projection>,
    filesystem_member: Option<tidefs_local_member::FilesystemVoterMember>,
}
impl Applied {
    fn read_grant(
        &self,
        offer: tidefs_delegation_rpc::GrantOffer,
        leaf: &[u8],
    ) -> std::io::Result<&volume::Volume> {
        let vol = self
            .volume
            .as_ref()
            .ok_or(std::io::ErrorKind::Unsupported)?;
        if self
            .table
            .read_leaf(offer)
            .is_none_or(|c| c.as_ref() != leaf)
            || vol.root() != offer.view.root_digest
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(vol)
    }
}
#[derive(Clone)]
pub struct Machine(Arc<Mutex<Applied>>);
impl Machine {
    pub fn from_genesis(domain: Domain) -> Self {
        Self::new(domain, None)
    }
    pub(super) fn new(domain: Domain, volume: Option<volume::Volume>) -> Self {
        let table = Reservations::from_genesis(domain.pool, domain.dataset);
        Self(Arc::new(Mutex::new(Applied {
            volume,
            filesystem: domain
                .filesystem
                .then(|| filesystem_apply::Projection::new(domain.root)),
            filesystem_member: None,
            domain,
            last: None,
            members: Members::default(),
            learner_admission: None,
            table,
        })))
    }
    pub(super) fn project(
        &self,
        entries: impl IntoIterator<Item = E>,
    ) -> Result<Vec<Decision>, ErrStore> {
        let mut s = self.0.lock().unwrap();
        let mut out = Vec::new();
        for e in entries {
            let id = e.log_id;
            if s.last.map_or(0, |p| p.index + 1) != id.index || !s.domain.valid_entry(&e) {
                return Err(failure(
                    ErrorVerb::Write,
                    "invalid or nonconsecutive committed entry",
                ));
            }
            let rec = match e.payload {
                EntryPayload::Membership(m) => {
                    let slot = block_learner::LEARNER;
                    if let Some(old) = s.members.membership().get_node(&slot) {
                        if m.get_node(&slot) != Some(old) {
                            return Err(failure(ErrorVerb::Write, "learner identity changed"));
                        }
                    } else if m.get_node(&slot).is_some() {
                        s.learner_admission = Some(id);
                    }
                    s.members = Members::new(Some(id), m);
                    None
                }
                EntryPayload::Blank => None,
                EntryPayload::Normal(r) => {
                    if r.domain != s.domain {
                        return Err(failure(ErrorVerb::Write, "foreign domain"));
                    }
                    Some(r)
                }
            };
            let d = if id.index == 0 {
                if s.members.log_id() != &Some(id) {
                    return Err(failure(ErrorVerb::Write, "missing genesis"));
                }
                Decision::NoChange
            } else {
                let pos = LogPosition {
                    index: Nz::new(id.index).unwrap(),
                    term: Nz::new(id.leader_id.term)
                        .ok_or_else(|| failure(ErrorVerb::Write, "zero term"))?,
                    config: Nz::MIN,
                };
                let Applied {
                    domain,
                    table,
                    volume,
                    filesystem,
                    filesystem_member,
                    ..
                } = &mut *s;
                let root = if let Some(fs) = filesystem.as_ref() {
                    fs.cursor.root()
                } else {
                    volume.as_ref().map_or(domain.root, volume::Volume::root)
                };
                if let Some((fs, record)) =
                    filesystem.as_mut().zip(rec.as_ref()).filter(|(_, record)| {
                        filesystem_apply::RecordEdit::decode(domain, &record.payload).is_some()
                    })
                {
                    table.apply_committed(pos, root, None).map_err(|e| {
                        failure(
                            ErrorVerb::Write,
                            format_args!("invalid filesystem position: {e:?}"),
                        )
                    })?;
                    fs.apply(
                        domain,
                        table,
                        pos,
                        &record.payload,
                        filesystem_member.as_mut(),
                    )
                    .map_err(|e| failure(ErrorVerb::Write, e))?
                } else if let Some(record) = rec.as_ref().filter(|r| r.payload.starts_with(b"TWRT"))
                {
                    table.apply_committed(pos, root, None).map_err(|e| {
                        failure(
                            ErrorVerb::Write,
                            format_args!("invalid write position: {e:?}"),
                        )
                    })?;
                    volume
                        .as_mut()
                        .ok_or_else(|| failure(ErrorVerb::Write, "no volume genesis"))?
                        .apply(domain, table, pos.index, pos.term.get(), &record.payload)
                        .map_err(|e| failure(ErrorVerb::Write, e))?
                } else {
                    match rec {
                        Some(r) => table.apply_committed_payload(pos, root, &r.payload),
                        None => table.apply_committed(pos, root, None),
                    }
                    .map_err(|e| {
                        failure(
                            ErrorVerb::Write,
                            format_args!("invalid reservation apply: {e:?}"),
                        )
                    })?
                }
            };
            if let Some(volume) = &s.volume {
                volume
                    .after_apply(id.index)
                    .map_err(|e| failure(ErrorVerb::Write, e))?;
            }
            s.last = Some(id);
            out.push(d);
        }
        Ok(out)
    }
    pub(super) fn learner_admission(&self) -> Option<(Id, BlockLearner)> {
        let s = self.0.lock().unwrap();
        match s.members.membership().get_node(&block_learner::LEARNER)? {
            LogNode::Learner(candidate) => Some((s.learner_admission?, candidate.clone())),
            LogNode::Genesis => None,
        }
    }

    pub(super) fn admits_learner(&self, expected: &BlockLearner) -> bool {
        let Ok(s) = self.0.try_lock() else { return false };
        matches!(s.members.membership().get_node(&block_learner::LEARNER),
            Some(LogNode::Learner(candidate)) if candidate == expected)
    }

    pub(super) fn learner_frontier(&self, hold: Nz) -> Option<(BlockLearner, LearnerFrontier)> {
        let s = self.0.try_lock().ok()?;
        if s.table.maintenance().hold != Some(hold) {
            return None;
        }
        let LogNode::Learner(candidate) = s.members.membership().get_node(&block_learner::LEARNER)? else {
            return None;
        };
        let id = s.last?;
        let index = Nz::new(id.index)?;
        if s.table.applied_index() != Some(index) {
            return None;
        }
        Some((candidate.clone(), LearnerFrontier {
            admission: Nz::new(s.learner_admission?.index)?, hold,
            term: Nz::new(id.leader_id.term)?, index, root: s.volume.as_ref()?.root(),
        }))
    }

    pub(super) fn bind_filesystem(&self, member: tidefs_local_member::FilesystemVoterMember) {
        self.0.lock().unwrap().filesystem_member = Some(member);
    }
    pub(super) fn filesystem_cursor(&self) -> tidefs_local_member::FilesystemApplyCursor {
        self.0.lock().unwrap().filesystem.as_ref().unwrap().cursor
    }
    pub(super) fn filesystem_read<T>(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        grant: Nz,
        leaf: &[u8],
        root: [u8; 32],
        read: impl FnOnce(
            &tidefs_local_member::FilesystemVoterMember,
        ) -> Result<T, tidefs_local_member::Error>,
    ) -> std::io::Result<T> {
        use std::io::ErrorKind;
        let s = self.0.lock().unwrap();
        if s.table
            .open_leaf(scope, grant, tidefs_delegation_rpc::Access::Write)
            .is_none_or(|l| l.as_ref() != leaf)
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let (fs, member) = s
            .filesystem
            .as_ref()
            .zip(s.filesystem_member.as_ref())
            .ok_or(ErrorKind::Unsupported)?;
        if fs.cursor.root() != root || member.cursor() != fs.cursor {
            return Err(ErrorKind::WouldBlock.into());
        }
        read(member).map_err(std::io::Error::other)
    }

    pub(super) fn admit_filesystem_edit(
        &self,
        request: filesystem_apply::EditRequest<'_>,
    ) -> std::io::Result<filesystem_apply::EditAdmission> {
        let s = self.0.lock().unwrap();
        let (fs, member) = s
            .filesystem
            .as_ref()
            .zip(s.filesystem_member.as_ref())
            .ok_or(std::io::ErrorKind::Unsupported)?;
        fs.admit(&s.domain, &s.table, member, request)
    }
    pub(super) fn canonical_block_for(
        &self,
        offer: tidefs_delegation_rpc::GrantOffer,
        at: u64,
        leaf: &[u8],
    ) -> std::io::Result<[u8; tidefs_delegation_rpc::VOLUME_BLOCK_BYTES]> {
        use std::io::ErrorKind;
        let prepared = {
            let s = self.0.lock().unwrap();
            s.read_grant(offer, leaf)?
                .prepare_read(at, tidefs_delegation_rpc::VOLUME_BLOCK_BYTES)?
        };
        let bytes = match prepared {
            volume::PreparedRead::Complete(bytes) => bytes,
            volume::PreparedRead::Detached(read) => {
                match read.read().map_err(std::io::Error::other)? {
                    Some(bytes) => {
                        self.0.lock().unwrap().read_grant(offer, leaf)?;
                        bytes
                    }
                    None => {
                        let s = self.0.lock().unwrap();
                        s.read_grant(offer, leaf)?
                            .read(at, tidefs_delegation_rpc::VOLUME_BLOCK_BYTES)?
                    }
                }
            }
        };
        bytes.try_into().map_err(|_| ErrorKind::InvalidData.into())
    }
    pub(super) fn write_receipt(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        grant: Nz,
        op: Nz,
        leaf: &[u8],
        digest: [u8; 32],
    ) -> std::io::Result<Option<WriteReply>> {
        let s = self.0.lock().unwrap();
        if (scope.pool, scope.dataset) != (s.domain.pool, s.domain.dataset) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        Ok(s.volume
            .as_ref()
            .ok_or(std::io::ErrorKind::Unsupported)?
            .receipt(scope, grant, op, leaf, digest))
    }
    pub(super) fn ingress(
        &self,
        req: &WriteRequest,
        leaf: &[u8],
    ) -> std::io::Result<Option<WriteReply>> {
        let s = self.0.lock().unwrap();
        s.volume
            .as_ref()
            .ok_or(std::io::ErrorKind::Unsupported)?
            .ingress(&s.domain, &s.table, req, leaf)
    }
    pub(super) fn read_writer(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        grant: Nz,
        leaf: &[u8],
        root: [u8; 32],
        at: u64,
        n: usize,
    ) -> Result<Vec<u8>, (&'static str, std::io::Error)> {
        let s = self.0.lock().unwrap();
        if s.table
            .open_leaf(scope, grant, tidefs_delegation_rpc::Access::Write)
            .is_none_or(|l| l.as_ref() != leaf)
        {
            return Err(("applied grant", std::io::ErrorKind::PermissionDenied.into()));
        }
        let vol = s
            .volume
            .as_ref()
            .ok_or_else(|| ("volume", std::io::ErrorKind::Unsupported.into()))?;
        if vol.root() != root {
            return Err(("applied root", std::io::ErrorKind::InvalidInput.into()));
        }
        vol.read(at, n).map_err(|e| ("member read", e))
    }
    pub(super) fn read(
        &self,
        pin: &tidefs_delegation_rpc::Use<'_>,
        grant: Nz,
        at: u64,
        n: usize,
    ) -> std::io::Result<([u8; 32], Vec<u8>)> {
        let s = self.0.lock().unwrap();
        let (scope, leaf) = pin.principal();
        if s.table
            .open_leaf(scope, grant, tidefs_delegation_rpc::Access::Read)
            != Some(leaf)
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let volume = s.volume.as_ref().ok_or(std::io::ErrorKind::Unsupported)?;
        Ok((volume.root(), volume.read(at, n)?))
    }
    pub(super) fn after_replay(&self) -> std::io::Result<()> {
        let mut s = self.0.lock().unwrap();
        let cursor = s.filesystem.as_ref().map(|fs| fs.cursor);
        if let Some((expected, member)) = cursor.zip(s.filesystem_member.as_mut()) {
            member
                .finish_replay(expected)
                .map_err(std::io::Error::other)?;
        }
        s.volume
            .as_ref()
            .map_or(Ok(()), volume::Volume::after_replay)
    }
    /// Local applied projection for planning proposals / diagnostics only. A
    /// former leader's view is not read authority, nor a successful acquire.
    pub fn inspect<T>(&self, f: impl FnOnce(&Reservations) -> T) -> T {
        f(&self.0.lock().unwrap().table)
    }

    pub(super) fn volume_reservation_status(
        &self,
    ) -> std::io::Result<tidefs_delegation_rpc::authority::WriterWait> {
        use std::io::ErrorKind;
        // Do not wait behind disk apply or expose the table if applying an
        // entry advanced it but failed before advancing the applied cursor.
        let s = self.0.try_lock().map_err(|_| ErrorKind::WouldBlock)?;
        let view = s
            .table
            .reservation_snapshot()
            .ok_or(ErrorKind::WouldBlock)?;
        if s.last.map(|id| id.index) != Some(view.applied_index.get()) {
            return Err(ErrorKind::WouldBlock.into());
        }
        Ok(view)
    }

    pub(super) fn volume_maintenance_status(
        &self,
    ) -> std::io::Result<(Nz, tidefs_delegation_rpc::authority::MaintenanceState)> {
        use std::io::ErrorKind;
        let s = self.0.try_lock().map_err(|_| ErrorKind::WouldBlock)?;
        let index = s.last.and_then(|id| Nz::new(id.index)).ok_or(ErrorKind::WouldBlock)?;
        if s.table.applied_index() != Some(index) {
            return Err(ErrorKind::WouldBlock.into());
        }
        Ok((index, s.table.maintenance()))
    }
}
fn unsupported() -> ErrStore {
    failure(ErrorVerb::Read, "snapshots disabled; retain complete log")
}
impl RaftSnapshotBuilder<Types> for Machine {
    async fn build_snapshot(&mut self) -> Result<Snapshot<Types>, ErrStore> {
        Err(unsupported())
    }
}
impl RaftStateMachine<Types> for Machine {
    type SnapshotBuilder = Self;
    async fn applied_state(&mut self) -> Result<(Option<Id>, Members), ErrStore> {
        let s = self.0.lock().unwrap();
        Ok((s.last, s.members.clone()))
    }
    async fn apply<I>(&mut self, entries: I) -> Result<Vec<Decision>, ErrStore>
    where
        I: IntoIterator<Item = E> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        self.project(entries)
    }
    async fn get_snapshot_builder(&mut self) -> Self {
        self.clone()
    }
    async fn begin_receiving_snapshot(&mut self) -> Result<Box<Cursor<Vec<u8>>>, ErrStore> {
        Err(unsupported())
    }
    async fn install_snapshot(
        &mut self,
        _: &SnapshotMeta<u64, LogNode>,
        _: Box<Cursor<Vec<u8>>>,
    ) -> Result<(), ErrStore> {
        Err(unsupported())
    }
    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot<Types>>, ErrStore> {
        Ok(None)
    }
}
