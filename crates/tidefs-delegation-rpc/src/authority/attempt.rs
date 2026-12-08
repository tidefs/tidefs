// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
// One permanent high-water record per scoped principal, with no eviction or
// wrap. Refuse additional principals instead of forgetting an old request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Intent {
    Try(Access, bool),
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
        &self,
        c: EnrolledHolder,
        mode: Access,
        seq: Nz,
        wants_cache: bool,
    ) -> Result<ReservationCommand, ApplyError> {
        if !self.valid(&c) || (wants_cache && mode != Access::Read) {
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
        &self,
        c: &EnrolledHolder,
        mode: Access,
        seq: Nz,
        wants_cache: bool,
    ) -> Option<Decision> {
        self.prior(c, Intent::Try(mode, wants_cache), seq)
    }
    pub(super) fn prior(&self, c: &EnrolledHolder, intent: Intent, seq: Nz) -> Option<Decision> {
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
            Decision::Offered(o) | Decision::OfferedCached(o)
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
        let d = if self.waiting.is_some()
            || self
                .rows
                .iter()
                .any(|r| r.client.scope.holder == c.scope.holder || r.client.leaf == c.leaf)
        {
            Decision::Busy
        } else if self.rows.is_empty() {
            self.issue(c.clone(), Access::Write, view, false)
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
        wants_cache: bool,
    ) -> Decision {
        if let Some(d) = self.prior_attempt_with_cache(c, mode, seq, wants_cache) {
            return d;
        }
        let blocked = self.waiting.is_some()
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
}
