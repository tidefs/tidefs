// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Withdraw an exact remote queue attempt even when its ticket never arrived.
//! No activation, release, or restoration of a recalled row in this path.
use super::{attempt::Intent, *};
enum Withdrawal {
    Mark,
    Remove(Nz),
    Reply(Decision),
}
impl Reservations {
    fn withdrawal(&self, c: &EnrolledHolder, seq: Nz) -> Withdrawal {
        use Withdrawal::*;
        if let Some(d) = self.exact_queue(c, seq) {
            return match d {
                Decision::Offered(o) => Reply(Decision::Issued(o.serial)),
                Decision::Waiting(t)
                    if self
                        .waiting
                        .as_ref()
                        .is_some_and(|(ticket, owner)| *ticket == t && owner == c) =>
                {
                    Remove(t)
                }
                Decision::Waiting(_) => Reply(Decision::Stale),
                d => Reply(d),
            };
        }
        match self.prior(c, Intent::Queue, seq) {
            Some(d) => Reply(d),
            // Do not overwrite the record for an outstanding offer when the
            // caller presents a different attempt number.
            None if self.rows.iter().any(|r| r.client == *c) => Reply(Decision::Stale),
            None => Mark,
        }
    }
    /// Call after a leader barrier. A proposal must be rechecked at apply:
    /// activation, another principal, or the original queue can race it.
    pub fn withdraw_queue(&self, c: &EnrolledHolder, seq: Nz) -> Result<QueuePlan, ApplyError> {
        if !self.valid(c) {
            return Err(ApplyError::InvalidEnrollment);
        }
        Ok(match self.withdrawal(c, seq) {
            Withdrawal::Reply(d) => QueuePlan::Reply(d),
            _ => QueuePlan::Propose(ReservationCommand {
                pool: self.pool,
                dataset: self.dataset,
                base: 0,
                action: Action::Withdraw(c.clone(), seq),
            }),
        })
    }
    pub(super) fn apply_withdraw(&mut self, c: &EnrolledHolder, seq: Nz) -> Decision {
        match self.withdrawal(c, seq) {
            Withdrawal::Reply(d) => return d,
            Withdrawal::Remove(t) => {
                self.waiting = None;
                self.resolve_ticket(t, Decision::Cancelled)
            }
            Withdrawal::Mark => self.remember(c, Intent::Queue, seq, Decision::Cancelled),
        }
        Decision::Cancelled
    }
}
