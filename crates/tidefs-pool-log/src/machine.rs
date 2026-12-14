// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use openraft::{
    storage::{EntryResponder, RaftStateMachine},
    type_config::alias::{SnapshotMetaOf, SnapshotOf, StoredMembershipOf},
    EntryPayload, ErrorVerb, OptionalSend, RaftSnapshotBuilder,
};
use futures_util::{Stream, TryStreamExt};
use std::{
    num::NonZeroU64 as Nz,
    sync::{Arc, Mutex},
};
use tidefs_delegation_rpc::authority::{LogPosition, Reservations};
use tidefs_membership_epoch::{block_cutover::BlockVoting, MemberId};
use crate::block_replacement::{self, Replacement};
type Members = StoredMembershipOf<Types>;
struct Applied {
    domain: Domain,
    last: Option<Id>,
    members: Members,
    learner_admission: Option<Id>,
    voting: BlockVoting,
    epoch: Nz,
    replacement: Option<(Nz, Replacement)>,
    table: Reservations,
    volume: Option<volume::Volume>,
    filesystem: Option<filesystem_apply::Projection>,
    filesystem_member: Option<tidefs_local_member::FilesystemVoterMember>,
}
impl Applied {
    fn learner_consensus(&self) -> Option<&BlockLearner> {
        match self.members.membership().get_node(&block_learner::LEARNER) {
            Some(LogNode::Learner(candidate)) => Some(candidate),
            _ => None,
        }
    }

    fn learner_phase(&self, candidate: &BlockLearner) -> crate::transport::LearnerPhase {
        use crate::transport::LearnerPhase;
        if matches!(self.voting, BlockVoting::Successor(_))
            && self.replacement.as_ref().is_some_and(|(_, plan)| plan.matches_candidate(candidate))
        {
            LearnerPhase::Promoted
        } else {
            LearnerPhase::Admitted
        }
    }

    fn held_learner(&self, hold: Nz) -> Option<(BlockLearner, LearnerFrontier)> {
        if self.table.maintenance().hold != Some(hold) {
            return None;
        }
        let LogNode::Learner(candidate) = self.members.membership().get_node(&block_learner::LEARNER)? else {
            return None;
        };
        let id = self.last?;
        let index = Nz::new(id.index)?;
        if self.table.applied_index() != Some(index) {
            return None;
        }
        Some((candidate.clone(), LearnerFrontier {
            admission: Nz::new(self.learner_admission?.index)?, hold,
            term: Nz::new(id.leader_id.term)?, index, root: self.volume.as_ref()?.root(),
        }))
    }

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
            voting: BlockVoting::Original,
            epoch: Nz::MIN,
            replacement: None,
            table,
        })))
    }
    pub(super) fn project(&self, e: E) -> io::Result<Decision> {
        let mut s = self.0.lock().unwrap();
        let id = e.log_id;
        if s.last.map_or(0, |p| p.index + 1) != id.index || !s.domain.valid_entry(&e) {
            return Err(failure(
                ErrorVerb::Write,
                "invalid or nonconsecutive committed entry",
            ));
        }
        let rec = match e.payload {
            EntryPayload::Membership(m) => {
                if let Some(fs) = &mut s.filesystem {
                    fs.limit = FilesystemSeat::limit(&m).ok_or_else(|| {
                        failure(ErrorVerb::Write, "invalid filesystem roster")
                    })?;
                }
                let slot = block_learner::LEARNER;
                let voting = block_replacement::voting_of(&m)
                    .ok_or_else(|| failure(ErrorVerb::Write, "invalid voting sets"))?;
                if let Some(old) = s.members.membership().get_node(&slot) {
                    if m.get_node(&slot) != Some(old) {
                        return Err(failure(ErrorVerb::Write, "learner identity changed"));
                    }
                } else if m.get_node(&slot).is_some() && voting == BlockVoting::Original {
                    s.learner_admission = Some(id);
                }
                if voting != s.voting {
                    let allowed = s.replacement.as_ref().is_some_and(|(_, plan)| {
                        s.voting.permits(voting, plan.seat)
                            && s.table.maintenance().hold == Some(plan.ready.hold)
                    });
                    if !allowed {
                        return Err(failure(ErrorVerb::Write, "membership change without exact held intent"));
                    }
                    s.epoch = Nz::new(id.index).and_then(|i| voting.epoch(i))
                        .and_then(|e| Nz::new(e.0))
                        .ok_or_else(|| failure(ErrorVerb::Write, "invalid membership epoch"))?;
                    s.voting = voting;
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
                config: s.epoch,
            };
            let lock_hold = s.replacement.is_some() && !matches!(s.voting, BlockVoting::Successor(_));
            let mut new_intent = None;
            let replacement = if let Some(r) = rec.as_ref().filter(|r| r.payload.starts_with(block_replacement::MAGIC)) {
                let intent = Replacement::decode(&r.payload).map_err(|e| failure(ErrorVerb::Write, e))?;
                Some(if let Some((index, old)) = &s.replacement {
                    if old == &intent { Decision::MaintenanceHeld(*index) } else { Decision::Stale }
                } else if s.voting == BlockVoting::Original
                    && s.held_learner(intent.ready.hold).is_some_and(|(candidate, frontier)| intent.matches_candidate(&candidate) && frontier == intent.ready)
                {
                    new_intent = Some(intent);
                    Decision::MaintenanceHeld(pos.index)
                } else {
                    Decision::Stale
                })
            } else {
                None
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
            let decision = if let Some(decision) = replacement {
                table.apply_committed(pos, root, None)
                    .map_err(|e| failure(ErrorVerb::Write, format_args!("invalid replacement position: {e:?}")))?;
                decision
            } else if lock_hold && rec.as_ref().is_some_and(|r| ReservationCommand::is_maintenance_resume_payload(&r.payload)) {
                table.apply_committed(pos, root, None)
                    .map_err(|e| failure(ErrorVerb::Write, format_args!("invalid locked hold position: {e:?}")))?;
                Decision::Busy
            } else if let Some((fs, record)) =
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
            };
            if let Some(plan) = new_intent {
                s.replacement = Some((pos.index, plan));
            }
            decision
        };
        if let Some(volume) = &s.volume {
            volume
                .after_apply(id.index)
                .map_err(|e| failure(ErrorVerb::Write, e))?;
        }
        s.last = Some(id);
        Ok(d)
    }
    pub(super) fn learner_admission(&self) -> Option<(Id, BlockLearner)> {
        let s = self.0.lock().unwrap();
        match s.members.membership().get_node(&block_learner::LEARNER)? {
            LogNode::Learner(candidate) => Some((s.learner_admission?, candidate.clone())),
            LogNode::Genesis | LogNode::Filesystem(_) => None,
        }
    }

    pub(super) fn learner_phase(&self, expected: &BlockLearner) -> Option<crate::transport::LearnerPhase> {
        let s = self.0.try_lock().ok()?;
        let candidate = s.learner_consensus()?;
        (candidate == expected).then(|| s.learner_phase(candidate))
    }

    pub(super) fn learner_frontier(&self, hold: Nz) -> Option<(BlockLearner, LearnerFrontier)> {
        self.0.try_lock().ok()?.held_learner(hold)
    }

    pub(super) fn check_learner_consensus(&self, slot: u64, local: Option<&BlockLearner>, reissued: bool,
        original_pin: Option<[u8; 32]>,
    ) -> std::io::Result<()> {
        use crate::transport::LearnerPhase::Promoted;
        use std::io::{Error, ErrorKind::PermissionDenied};
        let s = self.0.lock().unwrap();
        let admitted = s.learner_consensus();
        if reissued && !admitted.is_some_and(|candidate| s.learner_phase(candidate) == Promoted) {
            return Err(Error::new(PermissionDenied, "a promoted consensus reissue requires the final replacement in this journal"));
        }
        // The journal binding pins the leaf. The admitted descriptor also
        // pins the address and name that other voters use to reach slot 4.
        if slot == block_learner::LEARNER && admitted.is_some() && local != admitted {
            return Err(Error::new(PermissionDenied,
                "slot 4 requires the committed learner consensus identity (address, name and certificate)"));
        }
        if let Some(pin) = original_pin {
            if !admitted.is_some_and(|candidate| s.learner_phase(candidate) == Promoted && candidate.pin == pin) {
                return Err(Error::new(PermissionDenied,
                    "expected the original promoted consensus certificate from the final replacement in this journal"));
            }
        }
        Ok(())
    }

    pub(super) fn replacement(&self) -> (BlockVoting, Option<(Nz, Replacement)>) {
        let s = self.0.lock().unwrap();
        (s.voting, s.replacement.clone())
    }

    pub(super) fn voting_frontier(&self) -> (BlockVoting, Option<Id>) {
        let s = self.0.lock().unwrap();
        (s.voting, *s.members.log_id())
    }

    pub(super) fn candidate_consensus(&self) -> Option<(BlockLearner, crate::transport::LearnerPhase)> {
        let s = self.0.try_lock().ok()?;
        s.replacement.as_ref()?;
        let candidate = s.learner_consensus()?;
        Some((candidate.clone(), s.learner_phase(candidate)))
    }

    pub(super) fn admits_candidate_sender(&self) -> bool {
        self.0.try_lock().is_ok_and(|s| s.replacement.is_some() && s.learner_consensus().is_some())
    }

    pub(super) fn candidate_can_lead(&self) -> bool {
        self.0.try_lock().is_ok_and(|s| matches!(s.voting, BlockVoting::Successor(_)))
    }

    /// Once the intent commits, slot 4 must keep the endpoint that proved
    /// the service key. Pure learners can still run without one.
    pub(super) fn check_candidate_service(&self, service: Option<&crate::write_rpc::LocalReplacementService>) -> std::io::Result<bool> {
        let s = self.0.lock().unwrap();
        let final_membership = matches!(s.voting, BlockVoting::Successor(_));
        if service.is_some_and(|local| local.reissued) && (!final_membership || s.replacement.is_none()) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,
                "a holder-service reissue requires the final replacement in this journal"));
        }
        if s.replacement.as_ref().is_some_and(|(_, plan)| {
            !service.is_some_and(|local| plan.matches_service(&local.original))
        }) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,
                "slot 4 requires the committed holder-service identity (address, name, certificate and key)"));
        }
        Ok(final_membership)
    }

    pub(super) fn admits_replacement_election(
        &self, receiver: u64, effective: &Members, candidate_tail: Option<Id>,
        service: Option<&crate::write_rpc::LocalReplacementService>,
    ) -> bool {
        let Ok(s) = self.0.try_lock() else { return false };
        let Some((_, plan)) = &s.replacement else { return false };
        let membership = effective.membership();
        let Some(phase) = block_replacement::voting_of(membership) else { return false };
        if !matches!(phase, BlockVoting::Joint(seat) | BlockVoting::Successor(seat) if seat == plan.seat)
            || !matches!(membership.get_node(&block_learner::LEARNER),
                Some(LogNode::Learner(candidate)) if Some(candidate) == s.learner_consensus()
                    && plan.matches_candidate(candidate))
        {
            return false;
        }
        if receiver == block_learner::LEARNER {
            // Slot 4 can vote under joint before learning it has committed;
            // only applying final enables its own campaigns and holder I/O.
            return service.is_some_and(|local| plan.matches_service(&local.original));
        }
        // A live authenticated slot 4 cannot campaign without applying final.
        // The surviving original may only have stored joint. Let Raft check
        // its log and lease; a request ending at joint is not enough.
        plan.seat.successor().contains(&MemberId(receiver)) && (phase == BlockVoting::Successor(plan.seat)
            || effective.log_id().zip(candidate_tail).is_some_and(|(joint, tail)| joint.index < tail.index))
    }

    pub(super) fn published_replacement(&self) -> Option<(Nz, Replacement)> {
        let s = self.0.lock().unwrap();
        matches!(s.voting, BlockVoting::Successor(_)).then(|| s.replacement.clone()).flatten()
    }

    pub(super) fn retired_voter(&self, slot: u64) -> bool {
        matches!(self.0.lock().unwrap().voting, BlockVoting::Successor(r) if r.retiring().0 == slot)
    }

    pub(super) fn holds_service(&self, slot: u64) -> bool {
        // Static non-block profiles still use the original set.
        self.0.lock().unwrap().voting.holds_service(MemberId(slot))
    }

    pub(super) fn bind_filesystem(&self, member: tidefs_local_member::FilesystemVoterMember) {
        self.0.lock().unwrap().filesystem_member = Some(member);
    }
    pub(super) fn filesystem_seat(&self) -> std::io::Result<FilesystemSeat> {
        let s = self.0.lock().unwrap();
        let (journal, frames) = s
            .filesystem_member
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?
            .enrollment_limit()
            .map_err(std::io::Error::other)?;
        Ok(FilesystemSeat { journal, frames })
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
    // Before Raft starts, with both exclusive owners still held. Only a
    // tight append-only suffix needs a projection pass without publication.
    pub(super) fn defer_tight_suffix(
        &self,
        positions: u64,
    ) -> std::io::Result<Option<(tidefs_local_member::FilesystemVoterMember, u64)>> {
        let mut s = self.0.lock().unwrap();
        let Some(member) = &s.filesystem_member else {
            return Ok(None);
        };
        if !member
            .needs_exact_replay(positions)
            .map_err(std::io::Error::other)?
        {
            return Ok(None);
        }
        let charged = s.filesystem.as_ref().unwrap().charged;
        Ok(Some((s.filesystem_member.take().unwrap(), charged)))
    }

    pub(super) fn suffix_charge(&self, prefix_charge: u64) -> std::io::Result<u64> {
        let s = self.0.lock().unwrap();
        s.filesystem
            .as_ref()
            .and_then(|fs| fs.charged.checked_sub(prefix_charge))
            .ok_or_else(|| std::io::ErrorKind::InvalidData.into())
    }

    pub(super) fn publish_suffix_batch(
        &self,
        member: &mut tidefs_local_member::FilesystemVoterMember,
        entries: &[E],
    ) -> std::io::Result<()> {
        let s = self.0.lock().unwrap();
        let fs = s
            .filesystem
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        for entry in entries {
            fs.publish_projected(&s.domain, member, entry)?;
        }
        Ok(())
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
        writer: Option<&tidefs_delegation_rpc::authority::EnrolledHolder>,
    ) -> std::io::Result<crate::write_rpc::VolumeReservations> {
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
        Ok(crate::write_rpc::VolumeReservations {
            grants: view,
            own_pending_writer_ticket: writer.and_then(|owner| s.table.own_waiting_ticket(owner)),
        })
    }

    pub(super) fn volume_maintenance_status(
        &self,
    ) -> std::io::Result<crate::write_rpc::MaintenanceReply> {
        use crate::write_rpc::{MaintenanceReply, ReplacementStatus};
        use std::io::ErrorKind;
        let s = self.0.try_lock().map_err(|_| ErrorKind::WouldBlock)?;
        let index = s.last.and_then(|id| Nz::new(id.index)).ok_or(ErrorKind::WouldBlock)?;
        if s.table.applied_index() != Some(index) {
            return Err(ErrorKind::WouldBlock.into());
        }
        let replacement = match &s.replacement {
            None => ReplacementStatus::Original,
            Some((intent, plan)) => {
                let (intent, retired) = (*intent, plan.seat.retiring().0);
                match s.voting {
                    BlockVoting::Original => ReplacementStatus::Prepared { intent, retired },
                    BlockVoting::Joint(_) => ReplacementStatus::Joint { intent, retired },
                    BlockVoting::Successor(_) => ReplacementStatus::Committed { intent, retired },
                }
            }
        };
        Ok(MaintenanceReply::Status(index, s.table.maintenance(), replacement))
    }
}
fn unsupported() -> io::Error {
    failure(ErrorVerb::Read, "snapshots disabled; retain complete log")
}
impl RaftSnapshotBuilder<Types> for Machine {
    type SnapshotData = ();

    async fn build_snapshot(&mut self) -> io::Result<SnapshotOf<Types, ()>> {
        Err(unsupported())
    }
}
impl RaftStateMachine<Types> for Machine {
    type SnapshotData = ();
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> io::Result<(Option<Id>, Members)> {
        let s = self.0.lock().unwrap();
        Ok((s.last, s.members.clone()))
    }
    async fn apply<S>(&mut self, mut entries: S) -> io::Result<()>
    where
        S: Stream<Item = io::Result<EntryResponder<Types>>> + Unpin + OptionalSend,
    {
        while let Some((entry, respond)) = entries.try_next().await? {
            let decision = self.project(entry)?;
            if let Some(respond) = respond {
                respond.send(decision);
            }
        }
        Ok(())
    }
    async fn get_snapshot_builder(&mut self) -> Self {
        self.clone()
    }
    async fn install_snapshot(&mut self, _: &SnapshotMetaOf<Types>, _: ()) -> io::Result<()> {
        Err(unsupported())
    }
    async fn get_current_snapshot(&mut self) -> io::Result<Option<SnapshotOf<Types, ()>>> {
        Ok(None)
    }
}
