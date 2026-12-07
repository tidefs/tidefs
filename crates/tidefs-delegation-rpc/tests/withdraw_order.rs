// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::num::NonZeroU64 as Nz;
use tidefs_delegation_rpc::{
    authority::{
        Decision as D, EnrolledHolder, LogPosition, QueuePlan, ReservationCommand, Reservations,
    },
    Access, Scope,
};
fn client(k: u8) -> EnrolledHolder {
    EnrolledHolder {
        scope: Scope {
            pool: [1; 16],
            dataset: [2; 16],
            holder: [k; 16],
            incarnation: Nz::MIN,
        },
        leaf: vec![k].into(),
    }
}
fn table() -> Reservations {
    Reservations::from_genesis([1; 16], [2; 16])
}
fn cmd(p: QueuePlan) -> ReservationCommand {
    let QueuePlan::Propose(c) = p else {
        panic!("expected a proposal")
    };
    c
}
fn reply(p: QueuePlan) -> D {
    let QueuePlan::Reply(d) = p else {
        panic!("unexpected proposal")
    };
    d
}
fn apply(t: &mut Reservations, i: u64, c: &ReservationCommand) -> D {
    t.apply_committed_payload(
        LogPosition {
            index: Nz::new(i).unwrap(),
            term: Nz::MIN,
            config: Nz::MIN,
        },
        [3; 32],
        &c.log_payload(),
    )
    .unwrap()
}
#[test]
fn prepared_queue_and_withdraw_recheck_in_both_commit_orders() {
    let w = client(7);
    let n = Nz::MIN;
    let q = cmd(table().queue_writer(&w, n).unwrap());
    let withdraw = cmd(table().withdraw_queue(&w, n).unwrap());
    let mut t = table();
    assert_eq!(apply(&mut t, 1, &withdraw), D::Cancelled);
    assert_eq!(apply(&mut t, 2, &q), D::Stale);
    assert_eq!(apply(&mut t, 3, &withdraw), D::Cancelled);
    assert_eq!(t.blockers().count(), 0);
    let mut t = table();
    let D::Offered(o) = apply(&mut t, 1, &q) else {
        panic!("no writer")
    };
    assert_eq!(apply(&mut t, 2, &withdraw), D::Issued(o.serial));
    assert_eq!(t.blockers().collect::<Vec<_>>(), [o]);
    let recall = t.recall(o).unwrap();
    assert_eq!(apply(&mut t, 3, &recall), D::Recalling);
    assert_eq!(apply(&mut t, 4, &withdraw), D::Issued(o.serial));
    assert_eq!(apply(&mut t, 5, &q), D::Stale);
}
#[test]
fn another_principals_withdrawal_cannot_remove_a_waiter_or_renew_a_recall() {
    let n = Nz::MIN;
    let two = Nz::new(2).unwrap();
    let w = client(7);
    let other = client(8);
    let r = client(9);
    let mut t = table();
    let read = t.try_acquire(r.clone(), Access::Read, n).unwrap();
    let D::Offered(o) = apply(&mut t, 1, &read) else {
        panic!()
    };
    let q = cmd(t.queue_writer(&w, n).unwrap());
    let own = cmd(t.withdraw_queue(&w, n).unwrap());
    let foreign = cmd(t.withdraw_queue(&other, n).unwrap());
    let D::Waiting(ticket) = apply(&mut t, 2, &q) else {
        panic!()
    };
    let round = t.pending(r.scope, o.serial).unwrap();
    let wrong_leaf = EnrolledHolder {
        leaf: other.leaf.clone(),
        ..w.clone()
    };
    assert_eq!(reply(t.withdraw_queue(&wrong_leaf, n).unwrap()), D::Stale);
    assert_eq!(apply(&mut t, 3, &foreign), D::Cancelled);
    assert_eq!(t.waiting_ticket(), Some(ticket));
    assert_eq!(apply(&mut t, 4, &own), D::Cancelled);
    let next = cmd(t.queue_writer(&w, two).unwrap());
    let D::Waiting(new) = apply(&mut t, 5, &next) else {
        panic!()
    };
    assert_ne!(new, ticket);
    assert_eq!(apply(&mut t, 6, &own), D::Stale);
    assert_eq!(t.waiting_ticket(), Some(new));
    assert_eq!(t.pending(r.scope, o.serial).unwrap(), round);
    assert_eq!(t.blockers().collect::<Vec<_>>(), [o]);
}
