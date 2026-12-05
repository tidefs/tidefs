// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use openraft::{
    storage::RaftStateMachine, BasicNode, EntryPayload, ErrorVerb, OptionalSend,
    RaftSnapshotBuilder, Snapshot, SnapshotMeta, StoredMembership,
};
use std::{
    collections::BTreeSet,
    num::NonZeroU64 as Nz,
    sync::{Arc, Mutex},
};
use tidefs_delegation_rpc::authority::{LogPosition, Reservations};
type Members = StoredMembership<u64, BasicNode>;
struct Applied {
    domain: Domain,
    last: Option<Id>,
    members: Members,
    table: Reservations,
}
#[derive(Clone)]
pub struct Machine(Arc<Mutex<Applied>>);
impl Machine {
    pub fn from_genesis(domain: Domain) -> Self {
        let table = Reservations::from_genesis(domain.pool, domain.dataset);
        Self(Arc::new(Mutex::new(Applied {
            domain,
            last: None,
            members: Members::default(),
            table,
        })))
    }
    /// Local applied projection for planning proposals / diagnostics only. A
    /// former leader's view is not read authority, nor a successful acquire.
    pub fn inspect<T>(&self, f: impl FnOnce(&Reservations) -> T) -> T {
        f(&self.0.lock().unwrap().table)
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
        let mut s = self.0.lock().unwrap();
        let mut out = Vec::new();
        for e in entries {
            let id = e.log_id;
            if s.last.map_or(0, |p| p.index + 1) != id.index {
                return Err(failure(ErrorVerb::Write, "nonconsecutive apply"));
            }
            let rec = match e.payload {
                EntryPayload::Membership(m) => {
                    if id.index != 0
                        || m.get_joint_config() != &[BTreeSet::from([1, 2, 3])]
                        || m.nodes().count() != 3
                    {
                        return Err(failure(ErrorVerb::Write, "not fixed genesis"));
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
                let root = s.domain.root;
                match rec {
                    Some(r) => s.table.apply_committed_payload(pos, root, &r.payload),
                    None => s.table.apply_committed(pos, root, None),
                }
                .map_err(|e| {
                    failure(
                        ErrorVerb::Write,
                        format_args!("invalid reservation apply: {e:?}"),
                    )
                })?
            };
            s.last = Some(id);
            out.push(d);
        }
        Ok(out)
    }
    async fn get_snapshot_builder(&mut self) -> Self {
        self.clone()
    }
    async fn begin_receiving_snapshot(&mut self) -> Result<Box<Cursor<Vec<u8>>>, ErrStore> {
        Err(unsupported())
    }
    async fn install_snapshot(
        &mut self,
        _: &SnapshotMeta<u64, BasicNode>,
        _: Box<Cursor<Vec<u8>>>,
    ) -> Result<(), ErrStore> {
        Err(unsupported())
    }
    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot<Types>>, ErrStore> {
        Ok(None)
    }
}
