// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
// One permanent high-water record per scoped principal, with no eviction or
// wrap. Refuse additional principals instead of forgetting an old request.
pub(super) struct LastAttempt {
    client: EnrolledHolder,
    mode: Access,
    seq: Nz,
    offer: Option<GrantOffer>,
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
        if !self.valid(&c) {
            return Err(ApplyError::InvalidEnrollment);
        }
        Ok(ReservationCommand {
            pool: self.pool,
            dataset: self.dataset,
            base: 0,
            action: Action::Try(c, mode, seq),
        })
    }
    /// Some means no append needed (after a barrier). Never return historical
    /// authority for a row that was released or entered recall.
    pub fn prior_attempt(&self, c: &EnrolledHolder, mode: Access, seq: Nz) -> Option<Decision> {
        let Some(last) = self.attempts.iter().find(|a| a.client.scope == c.scope) else {
            return if seq != Nz::MIN {
                Some(Decision::Stale)
            } else if self.attempts.len() >= MAX_HOLDERS {
                Some(Decision::Busy)
            } else {
                None
            };
        };
        if last.client.leaf != c.leaf {
            return Some(Decision::Stale);
        }
        if last.seq.get().checked_add(1) == Some(seq.get()) {
            return None;
        }
        if last.seq != seq || last.mode != mode {
            return Some(Decision::Stale);
        }
        Some(match last.offer {
            None => Decision::Busy,
            Some(o) if self.open_leaf(o.scope, o.serial, mode) == Some(&c.leaf) => {
                Decision::Offered(o)
            }
            Some(_) => Decision::Stale,
        })
    }
    pub(super) fn apply_attempt(
        &mut self,
        c: &EnrolledHolder,
        mode: Access,
        seq: Nz,
        view: BoundView,
    ) -> Decision {
        if let Some(d) = self.prior_attempt(c, mode, seq) {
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
            self.issue(c.clone(), mode, view)
        };
        let last = LastAttempt {
            client: c.clone(),
            mode,
            seq,
            offer: match d {
                Decision::Offered(o) => Some(o),
                _ => None,
            },
        };
        if let Some(entry) = self.attempts.iter_mut().find(|r| r.client.scope == c.scope) {
            *entry = last
        } else {
            self.attempts.push(last)
        }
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
