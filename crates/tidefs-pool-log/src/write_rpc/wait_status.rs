// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only inspection on the acquire stream. No call to propose, offer or return.
use super::*;
use tidefs_delegation_rpc::{
    authority::{BlockingGrant, WriterWait, MAX_HOLDERS},
    Scope,
};
pub(super) const QUERY: u8 = 6;
pub(super) const VOLUME_QUERY: u8 = 8;
// The previous Busy-only query used 7. A passive probe never uses that request.
pub(super) const FILESYSTEM_QUERY: u8 = 17;
pub(super) fn query(opcode: u8) -> bool {
    matches!(opcode, QUERY | FILESYSTEM_QUERY | VOLUME_QUERY)
}
pub(super) const REPLY: u16 = 0x0312;
const PREFIX: usize = 40; // request digest and applied index; zero index means no authorized snapshot
const ROW: usize = 34; // holder, incarnation, serial, access, recall requested
fn valid_snapshot_len(len: usize) -> bool {
    (PREFIX..=PREFIX + ROW * MAX_HOLDERS).contains(&len) && (len - PREFIX).is_multiple_of(ROW)
}
pub(super) fn valid_len(opcode: u8, len: usize) -> bool {
    if opcode == VOLUME_QUERY {
        len.checked_sub(8).is_some_and(valid_snapshot_len)
    } else {
        valid_snapshot_len(len)
    }
}

/// One applied block reservation view. The ticket is visible only to its
/// authenticated writer, and is not an acquisition or cancellation receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeReservations {
    pub grants: WriterWait,
    pub own_pending_writer_ticket: Option<Nz>,
}

impl VolumeReservations {
    pub(super) fn encode(&self, hash: [u8; 32]) -> Vec<u8> {
        let mut reply = encode(hash, Some(&self.grants));
        reply.extend(self.own_pending_writer_ticket.map_or(0, Nz::get).to_le_bytes());
        reply
    }

    fn decode(b: &[u8]) -> io::Result<Self> {
        if !valid_len(VOLUME_QUERY, b.len()) { return Err(bad()); }
        let (view, ticket) = b.split_at(b.len() - 8);
        let grants = decode(view, Nz::MIN)?.ok_or_else(bad)?;
        let own_pending_writer_ticket = Nz::new(n(ticket, 0));
        if own_pending_writer_ticket.is_some_and(|ticket| ticket > grants.applied_index) {
            return Err(bad());
        }
        Ok(Self { grants, own_pending_writer_ticket })
    }
}
pub(super) fn encode(hash: [u8; 32], view: Option<&WriterWait>) -> Vec<u8> {
    let mut b = Vec::with_capacity(PREFIX + ROW * view.map_or(0, |v| v.blockers.len()));
    b.extend(hash);
    b.extend(view.map_or(0, |v| v.applied_index.get()).to_le_bytes());
    if let Some(v) = view {
        for r in &v.blockers {
            b.extend(r.holder);
            b.extend(r.incarnation.get().to_le_bytes());
            b.extend(r.serial.get().to_le_bytes());
            b.push(match r.mode {
                Access::Read => 1,
                Access::Write => 2,
            });
            b.push(u8::from(r.recall_requested));
        }
    }
    b
}
fn decode(b: &[u8], ticket: Nz) -> io::Result<Option<WriterWait>> {
    if !valid_snapshot_len(b.len()) {
        return Err(bad());
    }
    let Some(applied_index) = Nz::new(n(b, 32)) else {
        return if b.len() == PREFIX {
            Ok(None)
        } else {
            Err(bad())
        };
    };
    if applied_index < ticket {
        return Err(bad());
    }
    let mut blockers = Vec::with_capacity((b.len() - PREFIX) / ROW);
    for r in b[PREFIX..].chunks_exact(ROW) {
        blockers.push(BlockingGrant {
            holder: r[..16].try_into().unwrap(),
            incarnation: nz(r, 16)?,
            serial: nz(r, 24)?,
            mode: match r[32] {
                1 => Access::Read,
                2 => Access::Write,
                _ => return Err(bad()),
            },
            recall_requested: match r[33] {
                0 => false,
                1 => true,
                _ => return Err(bad()),
            },
        });
    }
    Ok(Some(WriterWait {
        applied_index,
        blockers,
    }))
}
impl Client {
    /// Inspect canonical block reservations with the enrolled block operator
    /// credential. Uses the same barrier and view as the writer query.
    pub async fn operator_volume_reservations(
        &self,
        id: u64,
        roster: [u8; 32],
    ) -> io::Result<VolumeReservations> {
        self.volume_reservations(id, super::acquire::operator_scope(&self.domain), roster)
            .await
    }

    /// Return one live canonical block reservation view for an enrolled
    /// writer, after confirming the expected voter roster and a fresh majority.
    /// Uses the credential directly without starting a holder or consuming an attempt.
    pub async fn volume_reservations(
        &self,
        id: u64,
        scope: Scope,
        roster: [u8; 32],
    ) -> io::Result<VolumeReservations> {
        if !self.domain.canonical_volume()
            || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset)
        {
            return Err(bad());
        }
        VolumeReservations::decode(
            &self.acquire_exchange(id, scope, VOLUME_QUERY, Nz::MIN.get(), Some(roster)).await?,
        )
    }

    /// Inspect committed reservations as an enrolled filesystem writer.
    /// A failed call is unknown. This does not start a holder or an attempt.
    pub async fn filesystem_reservations(&self, id: u64, scope: Scope) -> io::Result<Option<WriterWait>> {
        if !self.domain.filesystem || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset) {
            return Err(bad());
        }
        decode(
            &self.acquire_exchange(id, scope, FILESYSTEM_QUERY, Nz::MIN.get(), None).await?,
            Nz::MIN,
        )
    }

    /// Inspect only your own live writer ticket after a leader barrier. A failed
    /// call is unknown, not an empty set. None is not a grant or release receipt.
    pub async fn writer_wait(
        &self,
        id: u64,
        h: &Holder,
        ticket: Nz,
    ) -> io::Result<Option<WriterWait>> {
        let scope = self.holder_scope(h)?;
        decode(
            &self
                .acquire_exchange(id, scope, QUERY, ticket.get(), None)
                .await?,
            ticket,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn block_status_requires_a_confirmed_snapshot_and_bounds_the_ticket() {
        let at = Nz::new(9).unwrap();
        let status = VolumeReservations {
            grants: WriterWait { applied_index: at, blockers: vec![] },
            own_pending_writer_ticket: Some(at),
        };
        let mut bytes = status.encode([0; 32]);
        assert_eq!(VolumeReservations::decode(&bytes).unwrap(), status);
        assert!(VolumeReservations::decode(&bytes[..PREFIX]).is_err());
        bytes[PREFIX] = at.get() as u8 + 1;
        assert!(VolumeReservations::decode(&bytes).is_err());
        bytes[PREFIX] = 0;
        assert_eq!(VolumeReservations::decode(&bytes).unwrap().own_pending_writer_ticket, None);
        bytes[32] = 0;
        assert!(VolumeReservations::decode(&bytes).is_err());
    }
    #[test]
    fn bounded_status_is_distinct_from_absent_or_malformed() {
        let t = Nz::new(9).unwrap();
        let mut b = encode([0; 32], None);
        assert_eq!(decode(&b, t).unwrap(), None);
        b.extend([0; ROW]);
        assert!(decode(&b, t).is_err());
        let row = BlockingGrant {
            holder: [2; 16],
            incarnation: Nz::MIN,
            serial: t,
            mode: Access::Write,
            recall_requested: false,
        };
        let v = WriterWait {
            applied_index: t,
            blockers: vec![row; MAX_HOLDERS],
        };
        let b = encode([7; 32], Some(&v));
        assert_eq!(decode(&b, t).unwrap(), Some(v));
        assert!(!valid_len(QUERY, b.len() + ROW));
        assert!(!valid_len(QUERY, b.len() - 1));
        assert!(!valid_len(QUERY, usize::MAX));
        for (i, x) in [
            (32, 8),
            (PREFIX + 16, 0),
            (PREFIX + 24, 0),
            (PREFIX + 32, 0),
            (PREFIX + 33, 2),
        ] {
            let mut bad = b.clone();
            bad[i] = x;
            assert!(decode(&bad, t).is_err());
        }
    }
}
