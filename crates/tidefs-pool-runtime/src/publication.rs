// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One imported Pool has one publisher. The adapter owns neither the
//! predecessor nor the opportunity to retry. A physical maintenance job
//! excludes a root just as a selecting root excludes maintenance, but it
//! never supplies a successor debit or advances the semantic generation.
use super::*;
use crate::pending_payload::{CheckpointCredit, VolumeSeal};
use tidefs_local_object_store::{host_io::HostIo, pool::transactions::CheckpointTurn, pool::{CheckpointProtection, PendingHostCheckpoint}};

/// The mounted writer cannot widen a projection to a guarded commit.
/// Keep this distinct from physical permission to prepare a follower.
/// Both routes borrow the actual checkpoint stamp, never an ambient bit.
#[derive(Clone, Copy)]
pub struct FilesystemCut<'a> {
    pub(super) turn: &'a CheckpointTurn,
    projected: bool,
}

impl<'a> FilesystemCut<'a> {
    pub fn live(turn: &'a CheckpointTurn) -> Self { Self { turn, projected: false } }
    pub fn projected(turn: &'a CheckpointTurn) -> Self { Self { turn, projected: true } }
    pub fn post_only(self) -> bool { self.projected || !self.turn.permits_follower() }
    pub fn current(self) -> bool { self.turn.publication_host().is_some() }
    pub fn guarded_current(self) -> bool { !self.post_only() && self.turn.guarded_publication_current() }
}

impl PoolRuntime {
    /// Reject the wrong import before preparing any dependency, including
    /// the guarded route. Only the exact prior ticket can overlap a WRITE.
    pub fn admit_filesystem_cut(&mut self, cut: FilesystemCut<'_>) -> Result<bool> {
        if cut.turn.is_maintenance() { return Ok(false); }
        let Some(host) = cut.turn.publication_host() else {
            return Err(self.fence_hosted_publication("lost filesystem publication turn"));
        };
        self.pool.require_host(host)?;
        Ok(self.publisher.idle() && !self.pool.host_selector_busy())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhysicalOperation { Retain, Repack, Repair }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DerivativePhase { Owed, Posted }

/// The slot is protected by the Pool owner. The associated member ticket
/// remains live when the owner is dropped to wait for I/O. There is no
/// second slot for a different dataset or kind of writer.
#[derive(Debug, Default)]
pub(super) enum Publisher {
    #[default]
    Idle,
    File(CheckpointCredit),
    // The selected generation is unique within this Runtime's ledger.
    // Only its RootFlight owns the prepaid bytes and the physical ticket.
    Derivative { generation: u64, bytes: u64, phase: DerivativePhase },
    Volume { own: u64, peers: u64, placement: Option<PayloadCut>, credit: CheckpointCredit },
    Physical { host: HostIo, operation: PhysicalOperation },
}

impl Publisher {
    pub(super) fn idle(&self) -> bool { matches!(self, Self::Idle) }

    pub(super) fn residual(&self) -> Option<&CheckpointCredit> {
        match self { Self::File(credit) | Self::Volume { credit, .. } => Some(credit), _ => None }
    }

    pub(super) fn physical(&self, turn: &CheckpointTurn, op: PhysicalOperation) -> bool {
        matches!(self, Self::Physical { host, operation } if *operation == op
            && turn.belongs_to(host) && turn.publication_host().is_some())
    }

    pub(super) fn require_idle(&self) -> Result<()> {
        match self {
            Self::Idle => Ok(()),
            Self::Volume { .. } => Err(PoolRuntimeError::volume_selector_busy()),
            Self::File(_) | Self::Derivative { .. } | Self::Physical { .. } => Err(PoolRuntimeError::Io {
                operation: "hosted filesystem checkpoint selecting",
                path: PathBuf::from("Pool filesystem"),
                source: std::io::ErrorKind::WouldBlock.into(),
            }),
        }
    }
}

/// Semantic requirements that travel with a priced closure. Only files can
/// promise a derivative, and only a volume with an inventory can retire the
/// previous mirror through inventory instead of handing off both copies.
pub(super) enum RootContract {
    File { source: DatasetRootRef, derivative: Option<(ObjectKey, u64)> },
    Volume { own: u64, peers: u64, inventory: bool },
}

pub(super) struct RootOffer<'a> {
    pub closure: RootClosure<'a>,
    pub len: usize,
    pub protected: u64,
    pub contract: RootContract,
    pub deadline: Option<Instant>,
}

pub(super) enum RootIssue<'a> {
    Unfunded(RootClosure<'a>),
    Declined(RootClosure<'a>),
    Posted(RootFlight),
}

enum Candidate {
    Pending(CanonicalPoolRoot),
    Lost,
    Derivative,
    Installed,
}

/// The member owns the selection witnesses and the single in-flight port.
/// Keep the predecessor even after selection for any required final sync.
/// Never clone a root or a dependency list to post or to poll it.
pub(super) struct RootFlight {
    candidate: Candidate,
    pub pending: PendingHostCheckpoint,
    pub owner: Arc<PendingPayload>,
    pub generation: u64,
    pub epoch: u64,
    single: Option<RawCanonicalBirth>,
    len: usize,
}

impl RootFlight {
    pub(super) fn installed(&self) -> bool {
        matches!(self.candidate, Candidate::Installed | Candidate::Derivative)
    }

    pub(super) fn owes_derivative(&self) -> bool { matches!(self.candidate, Candidate::Derivative) }

    pub(super) fn abort(&mut self) {
        self.owner.fence();
        self.pending.abort();
        self.candidate = Candidate::Lost;
    }
}

impl Drop for RootFlight {
    fn drop(&mut self) {
        if matches!(self.candidate, Candidate::Pending(_) | Candidate::Derivative) { self.abort(); }
    }
}

pub(super) enum RootDependency<'a> {
    File(&'a DatasetRootRef),
    Volume { seal: &'a VolumeSeal, claim: &'a PayloadClaim, current: bool },
}

impl RootDependency<'_> {
    fn lost(&self, runtime: &mut PoolRuntime, reason: &'static str) -> PoolRuntimeError {
        match self {
            Self::File(_) => runtime.fence_hosted_publication(reason),
            Self::Volume { .. } => {
                runtime.pending_payload.fence();
                PoolRuntimeError::PublicationRequiresReopen
            }
        }
    }
}

impl PoolRuntime {
    /// One ownership observation covers both the logical group (which may
    /// be between member writes) and the physical installation/selector.
    pub fn try_carrier_drain(&self, host: &tidefs_local_object_store::host_io::HostIo, dataset: [u8; 16])
        -> tidefs_local_object_store::Result<Option<tidefs_local_object_store::pool::transactions::CarrierDrain>>
    {
        self.pool.require_host(host)?;
        if !self.publisher.idle() || self.import_dependencies().materializing(dataset) { return Ok(None); }
        Ok(host.transactions().try_carrier_drain())
    }

    pub fn hosted_volume_checkpoint_active(&self) -> bool {
        matches!(self.publisher, Publisher::Volume { .. })
    }

    pub fn hosted_exclusive_writer(&self) -> bool {
        matches!(self.publisher, Publisher::Derivative { .. } | Publisher::Volume { .. } | Publisher::Physical { .. })
    }

    /// A placement is not a new admission. Preserve the whole protected
    /// peer floor, including staged conversions and the replacement root.
    pub fn volume_covers_file(&self, claim: &PayloadClaim) -> bool {
        let Publisher::Volume { own, peers, placement: Some(cut), .. } = &self.publisher else { return false; };
        self.funded_at(cut, claim) && !self.publication_requires_reopen() && self.pool.host_selector_busy()
            && self.pending_metadata.is_none() && self.pool.has_single_raw_checkpoint_inventory()
            && claim.covered_by_volume_peers(self, *own, *peers)
    }

    /// No grant, storage or member state is consumed on a clean decline.
    /// A posted job cannot take this branch again, even if the caller goes
    /// away before the first barrier completes.
    pub(super) fn issue_root<'a>(&mut self, turn: &CheckpointTurn, offer: RootOffer<'a>)
        -> Result<RootIssue<'a>>
    {
        if turn.is_maintenance() {
            return Err(PoolRuntimeError::CorruptRoot("maintenance turn cannot post a canonical root"));
        }
        if matches!(offer.contract, RootContract::Volume { .. }) && !self.publisher.idle() {
            return Err(PoolRuntimeError::volume_selector_busy());
        }
        self.publisher.require_idle()?;
        let Some(host) = turn.publication_host() else {
            self.pending_payload.fence();
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        };
        self.pool.require_host(host)?;
        let RootOffer { mut closure, len, protected, contract, deadline } = offer;
        // An inventory change can move a root without changing its birth.
        // Bind before issue, never in the middle of a posted continuation.
        let single = self.raw_canonical_birth;
        if single != self.pool.settled_raw_canonical_birth() {
            return Ok(RootIssue::Declined(closure));
        }
        self.check_root_for_selection(&mut closure.next)?;
        let can_place_file = single.is_some() && turn.permits_follower();
        // Both contracts pay for a complete new root. A younger private
        // write cannot convert a file reservation altered by this root.
        let residual = |unchanged: bool| {
            if can_place_file && unchanged && self.root.file_reservations.total == closure.next.file_reservations.total {
                CheckpointCredit::snapshot(self, host)
            } else { Ok(CheckpointCredit::exclusive(host)) }
        };
        let (grant, derivative, inventory) = match contract {
            RootContract::File { source, derivative } => {
                if single.is_some() != self.can_protect_ordinary_root()
                    || self.dataset_root(source.dataset_id) != Some(source)
                    || source.kind != DatasetRootKind::Filesystem
                { return Ok(RootIssue::Declined(closure)); }
                let credit = residual(self.root.file_reservations.bytes.get(&source.dataset_id)
                    == closure.next.file_reservations.bytes.get(&source.dataset_id))?;
                (Publisher::File(credit), derivative, false)
            }
            RootContract::Volume { own, peers, inventory } => {
                if single.is_none() && !inventory { return Ok(RootIssue::Declined(closure)); }
                let credit = residual(true)?;
                // Only charges born before issue may use the older
                // physical envelope. A same-price private replacement
                // still has a new birth, even if another peer returns room.
                let placement = can_place_file.then(|| self.payload_cut());
                (Publisher::Volume { own, peers, placement, credit }, None, inventory)
            }
        };
        let protection = if single.is_some() {
            match derivative {
                Some((key, bytes)) => CheckpointProtection::WithDerivative { key, bytes },
                None => CheckpointProtection::Selected,
            }
        } else {
            if derivative.is_some() || self.root.replicated_volume.is_some()
                || self.external_mutation_deadline.is_some() || !self.pool.has_complete_raw_protection_mirror()
            { return Ok(RootIssue::Declined(closure)); }
            let predecessor = self.selected_canonical_predecessor_digest()?;
            if inventory { CheckpointProtection::MirrorInventory { predecessor } }
            else { CheckpointProtection::MirrorHandoff { predecessor } }
        };
        let generation = self.root.generation;
        let epoch = self.pool.placement_epoch();
        let RootClosure { next, entries } = &mut closure;
        let Some(funded) = self.pool.fund_checkpoint(entries, len, CheckpointBudget::Combined(protected))?
            else { return Ok(RootIssue::Unfunded(closure)); };
        if deadline.is_some_and(|end| Instant::now() >= end) { return Ok(RootIssue::Declined(closure)); }
        let post = funded.post_host_checkpoint(turn, protection, |frontiers| {
            next.member_next_records = frontiers;
            next.encode_for_selection()
        });
        let (pending, charge) = match post {
            Ok(Some(posted)) => posted,
            Ok(None) if !host.lost() && !self.publication_requires_reopen() => return Ok(RootIssue::Declined(closure)),
            Ok(None) => {
                self.pending_payload.fence();
                return Err(PoolRuntimeError::PublicationRequiresReopen);
            }
            Err(error) if host.lost() || self.publication_requires_reopen() => {
                self.pending_payload.fence();
                return Err(PoolRuntimeError::PublicationOutcomeUncertain(error));
            }
            Err(error) => return Err(error.into()),
        };
        self.publisher = match grant {
            Publisher::File(credit) => Publisher::File(credit.after_issue(self, charge, pending.protected_tail())),
            Publisher::Volume { own, peers, placement, credit } => Publisher::Volume {
                own, peers, placement, credit: credit.after_issue(self, charge, pending.protected_tail()),
            },
            other => other,
        };
        Ok(RootIssue::Posted(RootFlight {
            candidate: Candidate::Pending(closure.next),
            pending, generation, epoch, single, len, owner: Arc::clone(&self.pending_payload),
        }))
    }

    fn covers_dependency(&self, dependency: &RootDependency<'_>) -> bool {
        match (&self.publisher, dependency) {
            (Publisher::File(_), RootDependency::File(source)) => {
                self.dataset_root(source.dataset_id) == Some(**source)
            }
            (Publisher::Volume { own, peers, credit, .. }, RootDependency::Volume { seal, claim, current }) => {
                *current && seal.payment(self, claim).is_ok_and(|(amount, others)| {
                    amount == *own && (others <= *peers || credit.covers_live_ledger(self))
                })
            }
            _ => false,
        }
    }

    /// Only the original job may remove the grant. Validate the selected
    /// semantic predecessor while raw evidence is withheld. The lower
    /// publisher checks the exact receipts, physical frontier and ticket.
    pub(super) fn join_root(&mut self, host: &HostIo, flight: &mut RootFlight,
        dependency: RootDependency<'_>) -> Result<bool>
    {
        if !matches!(flight.candidate, Candidate::Pending(_)) || host.lost() || self.publication_requires_reopen()
            || self.pending_metadata.is_some() || self.external_mutation_deadline.is_some()
            || !Arc::ptr_eq(&flight.owner, &self.pending_payload)
            || self.root.generation != flight.generation || self.pool.placement_epoch() != flight.epoch
            || self.raw_canonical_birth != flight.single
            || (flight.single.is_none() && (self.root.replicated_volume.is_some()
                || !self.pool.has_complete_raw_protection_mirror()))
            || !self.covers_dependency(&dependency)
        {
            flight.abort();
            return Err(dependency.lost(self, "hosted checkpoint lost its selected predecessor"));
        }
        match self.pool.collect_host_checkpoint(&mut flight.pending) {
            Ok(false) => return Ok(false),
            Ok(true) => (),
            Err(error) => {
                flight.abort();
                self.pending_payload.fence();
                return Err(PoolRuntimeError::PublicationOutcomeUncertain(error));
            }
        }
        if host.lost() || self.publication_requires_reopen() {
            flight.abort();
            return Err(dependency.lost(self, "hosted checkpoint lost its final barrier"));
        }
        let Candidate::Pending(next) = std::mem::replace(&mut flight.candidate, Candidate::Lost) else {
            flight.abort();
            return Err(dependency.lost(self, "hosted checkpoint lost its candidate"));
        };
        if let Err(error) = self.finish_root_publication(next, flight.len, true) {
            flight.abort();
            return Err(error);
        }
        let bytes = flight.pending.protected_tail();
        if bytes == 0 {
            self.finish_flight(flight);
        } else {
            // Replace the prepare-time credit, not just the candidate.
            // Neither new edits nor already priced peers may draw it now.
            self.publisher = Publisher::Derivative { generation: self.generation(), bytes, phase: DerivativePhase::Owed };
            flight.candidate = Candidate::Derivative;
        }
        Ok(true)
    }

    pub(super) fn finish_flight(&mut self, flight: &mut RootFlight) {
        flight.candidate = Candidate::Installed;
        self.publisher = Publisher::Idle;
    }
}
