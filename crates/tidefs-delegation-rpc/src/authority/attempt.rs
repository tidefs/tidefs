// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
// One permanent high-water record per scoped principal, with no eviction or
// wrap. Refuse additional principals instead of forgetting an old request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Intent {
    Try(Access, CacheTiers),
    Queue,
}
/// A queue ticket stays part of the decision after activation or cancellation.
pub(super) struct LastAttempt {
    client: EnrolledHolder,
    intent: Intent,
    seq: Nz,
    ticket: Option<Nz>,
    result: Decision,
}
pub enum QueuePlan {
    Reply(Decision),
    Propose(ReservationCommand),
}
impl Reservations {
    /// A remote principal cannot submit its own WAL record. The ingress binds
    /// both scope and allowed access to trusted enrollment before calling this.
    pub fn try_acquire(
        &self,
        c: EnrolledHolder,
        mode: Access,
        seq: Nz,
    ) -> Result<ReservationCommand, ApplyError> {
        self.try_acquire_with_cache(c, mode, seq, false)
    }

    pub fn try_acquire_with_cache(
        &self, c: EnrolledHolder, mode: Access, seq: Nz, wants_cache: bool,
    ) -> Result<ReservationCommand, ApplyError> {
        self.try_acquire_with_tiers(c, mode, seq, CacheTiers::new(wants_cache, false))
    }

    pub fn try_acquire_with_tiers(
        &self, c: EnrolledHolder, mode: Access, seq: Nz, wants_cache: CacheTiers,
    ) -> Result<ReservationCommand, ApplyError> {
        let provisioned = CacheTiers::new(self.cache_slots.is_some(), self.disk_slots.is_some());
        if !self.valid(&c) || !provisioned.allows(wants_cache) || (wants_cache != CacheTiers::None && mode != Access::Read) {
            return Err(ApplyError::InvalidEnrollment);
        }
        Ok(ReservationCommand {
            pool: self.pool,
            dataset: self.dataset,
            base: 0,
            action: Action::Try(c, mode, seq, wants_cache),
        })
    }
    /// Some means no append needed (after a barrier). Never return historical
    /// authority for a row that was released or entered recall.
    pub fn prior_attempt(&self, c: &EnrolledHolder, mode: Access, seq: Nz) -> Option<Decision> {
        self.prior_attempt_with_cache(c, mode, seq, false)
    }

    pub fn prior_attempt_with_cache(
        &self, c: &EnrolledHolder, mode: Access, seq: Nz, wants_cache: bool,
    ) -> Option<Decision> {
        self.prior_attempt_with_tiers(c, mode, seq, CacheTiers::new(wants_cache, false))
    }

    pub fn prior_attempt_with_tiers(
        &self, c: &EnrolledHolder, mode: Access, seq: Nz, wants_cache: CacheTiers,
    ) -> Option<Decision> {
        self.prior(c, Intent::Try(mode, wants_cache), seq)
    }
    /// Inspect current rows only for this principal's exact recorded Busy
    /// write attempt. A synthetic Busy (e.g. full attempt table) isn't a record.
    pub fn busy_writer_reservations(
        &self,
        owner: &EnrolledHolder,
        attempt: Nz,
    ) -> Option<super::WriterWait> {
        self.attempts
            .iter()
            .any(|last| {
                last.client == *owner
                    && last.intent == Intent::Try(Access::Write, CacheTiers::None)
                    && last.seq == attempt
                    && last.result == Decision::Busy
            })
            .then(|| self.reservation_snapshot())
            .flatten()
    }
    pub(super) fn prior(&self, c: &EnrolledHolder, intent: Intent, seq: Nz) -> Option<Decision> {
        if self.retired_holder(c) {
            return Some(Decision::Stale);
        }
        let Some(last) = self.attempts.iter().find(|a| a.client.scope == c.scope) else {
            return if seq != Nz::MIN {
                Some(Decision::Stale)
            } else if self.attempts.len() >= MAX_HOLDERS {
                Some(Decision::Busy)
            } else {
                None
            };
        };
        if last.client != *c {
            return Some(Decision::Stale);
        }
        if last.seq.get().checked_add(1) == Some(seq.get())
            && !matches!(last.result, Decision::Waiting(_))
        {
            return None;
        }
        if last.seq != seq || last.intent != intent {
            return Some(Decision::Stale);
        }
        Some(match last.result {
            // Never replay a disk-bearing offer after it was surrendered.
            Decision::OfferedDisk(o) | Decision::OfferedBoth(o)
                if self.rows.iter().any(|r| r.offer == o && r.disk_surrendered.is_some()) => {
                Decision::Stale
            }
            Decision::Offered(o) | Decision::OfferedCached(o) | Decision::OfferedDisk(o) | Decision::OfferedBoth(o)
                if self.open_leaf(o.scope, o.serial, o.mode) != Some(&c.leaf) => {
                Decision::Stale
            }
            Decision::Cancelled => Decision::Stale,
            d => d,
        })
    }
    pub(super) fn remember(
        &mut self,
        c: &EnrolledHolder,
        intent: Intent,
        seq: Nz,
        result: Decision,
    ) {
        let last = LastAttempt {
            client: c.clone(),
            intent,
            seq,
            ticket: match result {
                Decision::Waiting(t) => Some(t),
                _ => None,
            },
            result,
        };
        if let Some(entry) = self.attempts.iter_mut().find(|r| r.client.scope == c.scope) {
            *entry = last
        } else {
            self.attempts.push(last)
        }
    }
    pub(super) fn exact_queue(&self, c: &EnrolledHolder, seq: Nz) -> Option<Decision> {
        self.attempts
            .iter()
            .find(|a| a.client == *c && a.seq == seq && a.intent == Intent::Queue)
            .map(|a| a.result)
    }
    pub(super) fn resolve_ticket(&mut self, ticket: Nz, result: Decision) {
        if let Some(a) = self
            .attempts
            .iter_mut()
            .find(|a| a.result == Decision::Waiting(ticket))
        {
            a.result = result
        }
    }
    /// A retry of the original request may activate only its own queue entry.
    /// Outstanding blockers, including recalling rows, need no fresh log entry.
    pub fn queue_writer(&self, c: &EnrolledHolder, seq: Nz) -> Result<QueuePlan, ApplyError> {
        if !self.valid(c) {
            return Err(ApplyError::InvalidEnrollment);
        }
        Ok(match self.prior(c, Intent::Queue, seq) {
            Some(Decision::Waiting(t))
                if self.rows.is_empty()
                    && self
                        .waiting
                        .as_ref()
                        .is_some_and(|(id, who)| *id == t && who == c) =>
            {
                QueuePlan::Propose(self.activate_writer(t))
            }
            Some(d) => QueuePlan::Reply(d),
            None => QueuePlan::Propose(ReservationCommand {
                pool: self.pool,
                dataset: self.dataset,
                base: 0,
                action: Action::Queue(c.clone(), seq),
            }),
        })
    }
    pub fn cancel_queued(&self, c: &EnrolledHolder, ticket: Nz) -> QueuePlan {
        match self
            .attempts
            .iter()
            .find(|a| a.ticket == Some(ticket) && a.client == *c)
            .map(|a| a.result)
        {
            Some(Decision::Waiting(t)) if t == ticket => {
                QueuePlan::Propose(self.cancel_writer(ticket))
            }
            Some(Decision::Cancelled) => QueuePlan::Reply(Decision::Cancelled),
            _ => QueuePlan::Reply(Decision::Stale),
        }
    }
    pub(super) fn apply_queue(
        &mut self,
        c: &EnrolledHolder,
        seq: Nz,
        view: BoundView,
        pos: LogPosition,
    ) -> Decision {
        if let Some(d) = self.prior(c, Intent::Queue, seq) {
            return d;
        }
        let d = if self.maintenance.hold.is_some() || self.waiting.is_some()
            || self
                .rows
                .iter()
                .any(|r| r.client.scope.holder == c.scope.holder || r.client.leaf == c.leaf)
        {
            Decision::Busy
        } else if self.rows.is_empty() {
            self.issue(c.clone(), Access::Write, view, CacheTiers::None)
        } else {
            self.waiting = Some((pos.index, c.clone()));
            // Preserve a current recall so a queued request cannot invalidate
            // a previously dispatched return; stale rounds are refreshed.
            for row in &mut self.rows {
                if row
                    .closing
                    .is_none_or(|p| (p.term, p.config) != (pos.term, pos.config))
                {
                    row.closing = Some(pos)
                }
            }
            Decision::Waiting(pos.index)
        };
        self.remember(c, Intent::Queue, seq, d);
        d
    }
    pub(super) fn apply_attempt(
        &mut self,
        c: &EnrolledHolder,
        mode: Access,
        seq: Nz,
        view: BoundView,
        wants_cache: CacheTiers,
    ) -> Decision {
        if let Some(d) = self.prior_attempt_with_tiers(c, mode, seq, wants_cache) {
            return d;
        }
        let blocked = self.maintenance.hold.is_some() || self.waiting.is_some()
            || self.rows.len() >= MAX_HOLDERS
            || self.rows.iter().any(|r| {
                r.client.scope.holder == c.scope.holder
                    || r.client.leaf == c.leaf
                    || mode == Access::Write
                    || r.offer.mode == Access::Write
            });
        let d = if blocked {
            Decision::Busy
        } else {
            self.issue(c.clone(), mode, view, wants_cache)
        };
        self.remember(c, Intent::Try(mode, wants_cache), seq, d);
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_surrender_replays_once_without_releasing_ram_or_the_grant() {
        let pool = [1; 16];
        let dataset = [2; 16];
        let root = [3; 32];
        let client = |id| EnrolledHolder {
            scope: Scope { pool, dataset, holder: [id; 16], incarnation: Nz::MIN },
            leaf: vec![id].into(),
        };
        let a = client(4);
        let b = client(5);
        let table = || Reservations::with_peer_cache_limits(pool, dataset, Some(1), Some(1));
        let mut t = table();
        let mut history = Vec::new();
        let mut commit = |t: &mut Reservations, c: ReservationCommand, term| {
            let pos = LogPosition {
                index: Nz::new(history.len() as u64 + 1).unwrap(),
                term: Nz::new(term).unwrap(), config: Nz::MIN,
            };
            let payload = c.log_payload();
            let result = t.apply_committed_payload(pos, root, &payload).unwrap();
            history.push((pos, payload));
            result
        };
        let acquire = |t: &Reservations, c| t.try_acquire_with_tiers(c, Access::Read, Nz::MIN, CacheTiers::Both).unwrap();
        let request = acquire(&t, a.clone());
        let Decision::OfferedBoth(first) = commit(&mut t, request, 1) else { panic!("expected both tiers") };
        assert!(t.surrender_disk(&b, first.serial).is_none());
        let mut wrong_leaf = a.clone();
        wrong_leaf.leaf = vec![8].into();
        assert!(t.surrender_disk(&wrong_leaf, first.serial).is_none());
        let Some(QueuePlan::Propose(surrender)) = t.surrender_disk(&a, first.serial) else { panic!("expected surrender") };
        assert!(!ReservationCommand::valid_budgeted_payload(pool, dataset, &surrender.log_payload()));
        let Decision::DiskSurrendered(index) = commit(&mut t, surrender.clone(), 1) else { panic!("expected receipt") };
        assert_eq!(t.read_leaf(first), Some(&a.leaf));
        assert_eq!(t.prior_attempt_with_tiers(&a, Access::Read, Nz::MIN, CacheTiers::Both), Some(Decision::Stale));
        let request = acquire(&t, b.clone());
        let Decision::OfferedDisk(second) = commit(&mut t, request, 2) else { panic!("only disk is reusable") };
        assert_eq!(commit(&mut t, surrender, 2), Decision::DiskSurrendered(index));
        let third = acquire(&t, client(6));
        assert!(matches!(commit(&mut t, third, 2), Decision::Offered(_)));
        let mut replayed = table();
        for (pos, payload) in history {
            replayed.apply_committed_payload(pos, root, &payload).unwrap();
        }
        assert!(matches!(replayed.surrender_disk(&a, first.serial),
                         Some(QueuePlan::Reply(Decision::DiskSurrendered(i))) if i == index));
        assert_eq!(replayed.read_leaf(first), Some(&a.leaf));
        assert_eq!(replayed.read_leaf(second), Some(&b.leaf));
        assert_eq!(replayed.rows.iter().filter(|r| r.disk).count(), 1);
        assert_eq!(replayed.rows.iter().filter(|r| r.cached).count(), 1);
    }

    #[test]
    fn maintenance_orders_admission_and_retries_against_the_durable_revision() {
        let pool = [1; 16];
        let dataset = [2; 16];
        let mut table = Reservations::from_genesis(pool, dataset);
        let client = |id| EnrolledHolder {
            scope: Scope { pool, dataset, holder: [id; 16], incarnation: Nz::MIN },
            leaf: vec![id].into(),
        };
        let reader = client(7);
        let writer = client(8);
        let enter = table.hold_volume(0);
        let read = table.try_acquire(reader.clone(), Access::Read, Nz::MIN).unwrap();
        let QueuePlan::Propose(queue) = table.queue_writer(&writer, Nz::MIN).unwrap() else {
            panic!("expected a queue proposal")
        };
        assert!(ReservationCommand::valid_payload(pool, dataset, true, &enter.log_payload()));
        assert!(!ReservationCommand::valid_payload(pool, dataset, false, &enter.log_payload()));

        let mut history = Vec::new();
        let mut commit = |t: &mut Reservations, c: &ReservationCommand| {
            let pos = LogPosition {
                index: Nz::new(history.len() as u64 + 1).unwrap(), term: Nz::MIN, config: Nz::MIN,
            };
            let bytes = c.log_payload();
            let d = t.apply_committed_payload(pos, [3; 32], &bytes).unwrap();
            history.push((pos, bytes));
            d
        };
        assert_eq!(commit(&mut table, &enter), Decision::MaintenanceHeld(Nz::MIN));
        assert_eq!(commit(&mut table, &read), Decision::Busy);
        assert_eq!(commit(&mut table, &queue), Decision::Busy);
        assert_eq!(commit(&mut table, &enter), Decision::MaintenanceHeld(Nz::MIN));
        let wrong = table.resume_volume(Nz::new(4).unwrap());
        assert_eq!(commit(&mut table, &wrong), Decision::Stale);
        let resume = table.resume_volume(Nz::MIN);
        let Decision::MaintenanceResumed(revision) = commit(&mut table, &resume) else {
            panic!("exact resume refused")
        };
        assert_eq!(commit(&mut table, &resume), Decision::MaintenanceResumed(revision));
        assert_eq!(commit(&mut table, &enter), Decision::Stale);
        assert_eq!(commit(&mut table, &queue), Decision::Busy, "a previously refused attempt is not retried as new");
        let read = table.try_acquire(reader, Access::Read, Nz::new(2).unwrap()).unwrap();
        assert!(matches!(commit(&mut table, &read), Decision::Offered(_)));
        let enter = table.hold_volume(revision.get());
        assert_eq!(commit(&mut table, &enter), Decision::Busy);
        let QueuePlan::Propose(queue) = table.queue_writer(&writer, Nz::new(2).unwrap()).unwrap() else {
            panic!("expected a fresh queue proposal")
        };
        assert!(matches!(commit(&mut table, &queue), Decision::Waiting(_)));
        assert_eq!(commit(&mut table, &enter), Decision::Busy);

        let mut replayed = Reservations::from_genesis(pool, dataset);
        for (pos, bytes) in history {
            replayed.apply_committed_payload(pos, [3; 32], &bytes).unwrap();
            if pos.index.get() == 5 {
                assert_eq!(replayed.maintenance().hold, Some(Nz::MIN));
                assert_eq!(replayed.blockers().count(), 0);
            }
        }
        assert_eq!(replayed.maintenance(), MaintenanceState { revision: revision.get(), hold: None });
        assert_eq!(replayed.blockers().count(), 1);
    }

    #[test]
    fn retirement_orders_against_live_grants_and_writer_tickets() {
        let pool = [1; 16];
        let dataset = [2; 16];
        let mut table = Reservations::from_genesis(pool, dataset);
        let client = |id| EnrolledHolder {
            scope: Scope { pool, dataset, holder: [id; 16], incarnation: Nz::MIN },
            leaf: vec![id].into(),
        };
        let reader = client(7);
        let writer = client(8);
        let retire_reader = table.retire_holder(&reader).unwrap();
        let retire_writer = table.retire_holder(&writer).unwrap();
        let acquire = table.try_acquire(reader.clone(), Access::Read, Nz::MIN).unwrap();
        let QueuePlan::Propose(queue) = table.queue_writer(&writer, Nz::MIN).unwrap() else {
            panic!("expected a queue proposal")
        };
        let mut index = 0;
        let mut commit = |t: &mut Reservations, c: &ReservationCommand| {
            index += 1;
            t.apply_committed_payload(LogPosition {
                index: Nz::new(index).unwrap(), term: Nz::MIN, config: Nz::MIN,
            }, [3; 32], &c.log_payload()).unwrap()
        };
        let Decision::Offered(offer) = commit(&mut table, &acquire) else {
            panic!("reader refused")
        };
        assert_eq!(commit(&mut table, &retire_reader), Decision::Busy);
        assert_eq!(table.open_leaf(reader.scope, offer.serial, Access::Read), Some(&reader.leaf));
        let Decision::Waiting(ticket) = commit(&mut table, &queue) else { panic!("not queued") };
        assert_eq!(commit(&mut table, &retire_writer), Decision::Busy);
        assert_eq!(commit(&mut table, &retire_reader), Decision::Busy);
        let cancel = table.cancel_writer(ticket);
        assert_eq!(commit(&mut table, &cancel), Decision::Cancelled);
        let Decision::HolderRetired(first) = commit(&mut table, &retire_writer) else {
            panic!("retirement refused after cancelling ticket")
        };
        assert_eq!(commit(&mut table, &queue), Decision::Stale);
        assert_eq!(commit(&mut table, &retire_writer), Decision::HolderRetired(first));
        assert_eq!(table.retirement_receipt(&writer), Some(first));
        assert_eq!(table.blockers().count(), 1);
    }

    #[test]
    fn queued_writer_blocks_prepared_try_and_duplicate_cannot_change_its_decision() {
        let pool = [1; 16];
        let dataset = [2; 16];
        let root = [3; 32];
        let mut table = Reservations::from_genesis(pool, dataset);
        let client = |n| EnrolledHolder {
            scope: Scope {
                pool,
                dataset,
                holder: [n; 16],
                incarnation: Nz::MIN,
            },
            leaf: vec![n].into(),
        };
        let reader = client(7);
        let writer = client(8);
        // Both would have been compatible in the empty table. Order the queued
        // writer before the already prepared read attempt from another client.
        let req = table
            .try_acquire(reader.clone(), Access::Read, Nz::MIN)
            .unwrap();
        let wait = table.acquire(writer, Access::Write).unwrap();
        let mut index = 0;
        let mut commit = |t: &mut Reservations, c: &ReservationCommand| {
            index += 1;
            t.apply_committed_payload(
                LogPosition {
                    index: Nz::new(index).unwrap(),
                    term: Nz::MIN,
                    config: Nz::MIN,
                },
                root,
                &c.log_payload(),
            )
            .unwrap()
        };
        let Decision::Waiting(ticket) = commit(&mut table, &wait) else {
            panic!("no ticket")
        };
        assert_eq!(commit(&mut table, &req), Decision::Busy);
        let cancel = table.cancel_writer(ticket);
        assert_eq!(commit(&mut table, &cancel), Decision::Cancelled);
        assert_eq!(commit(&mut table, &req), Decision::Busy);
        assert_eq!(table.blockers().count(), 0);
        let req = table
            .try_acquire(reader, Access::Read, Nz::new(2).unwrap())
            .unwrap();
        let Decision::Offered(o) = commit(&mut table, &req) else {
            panic!("next attempt refused")
        };
        assert_eq!(commit(&mut table, &req), Decision::Offered(o));
        assert_eq!(table.blockers().count(), 1);
        let recall = table.recall(o).unwrap();
        assert_eq!(commit(&mut table, &recall), Decision::Recalling);
        assert_eq!(commit(&mut table, &req), Decision::Stale);
        assert!(table.pending(o.scope, o.serial).is_some());
    }
    #[test]
    fn filesystem_busy_snapshot_requires_exact_recorded_writer_attempt() {
        let pool = [1; 16];
        let dataset = [2; 16];
        let mut table = Reservations::from_genesis(pool, dataset);
        let principal = |n| EnrolledHolder {
            scope: Scope {
                pool,
                dataset,
                holder: [n; 16],
                incarnation: Nz::MIN,
            },
            leaf: vec![n].into(),
        };
        let (current, contender, outsider) = (principal(11), principal(12), principal(13));
        let mut index = 0;
        let mut commit = |t: &mut Reservations, c: ReservationCommand| {
            index += 1;
            t.apply_committed_payload(
                LogPosition {
                    index: Nz::new(index).unwrap(),
                    term: Nz::MIN,
                    config: Nz::MIN,
                },
                [3; 32],
                &c.log_payload(),
            )
            .unwrap()
        };
        let acquire = table.try_acquire(current, Access::Write, Nz::MIN).unwrap();
        let Decision::Offered(o) = commit(&mut table, acquire) else {
            panic!("no writer")
        };
        assert_eq!(table.busy_writer_reservations(&contender, Nz::MIN), None);
        let read = table
            .try_acquire(contender.clone(), Access::Read, Nz::MIN)
            .unwrap();
        assert_eq!(commit(&mut table, read), Decision::Busy);
        assert_eq!(table.busy_writer_reservations(&contender, Nz::MIN), None);
        let attempt = Nz::new(2).unwrap();
        let write = table
            .try_acquire(contender.clone(), Access::Write, attempt)
            .unwrap();
        assert_eq!(commit(&mut table, write), Decision::Busy);
        assert_eq!(table.busy_writer_reservations(&contender, Nz::MIN), None);
        assert_eq!(table.busy_writer_reservations(&outsider, attempt), None);
        let mut wrong_leaf = contender.clone();
        wrong_leaf.leaf = outsider.leaf;
        assert_eq!(table.busy_writer_reservations(&wrong_leaf, attempt), None);
        let before = table.busy_writer_reservations(&contender, attempt).unwrap();
        assert_eq!(before.applied_index, Nz::new(3).unwrap());
        assert_eq!(
            before.blockers,
            [super::super::BlockingGrant {
                holder: o.scope.holder,
                incarnation: o.scope.incarnation,
                serial: o.serial,
                mode: Access::Write,
                recall_requested: false,
            }]
        );
        let recall = table.recall(o).unwrap();
        assert_eq!(commit(&mut table, recall), Decision::Recalling);
        let after = table.busy_writer_reservations(&contender, attempt).unwrap();
        assert_eq!(after.applied_index, Nz::new(4).unwrap());
        assert!(after.blockers[0].recall_requested);
        assert_eq!(table.waiting_ticket(), None);
        assert_eq!(table.blockers().collect::<Vec<_>>(), [o]);
    }
}
