// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only inspection on the acquire stream. No call to propose, offer or return.
use super::*;
use tidefs_delegation_rpc::{
    authority::{BlockingGrant, WriterWait, MAX_HOLDERS},
    Scope,
};
pub(super) const QUERY: u8 = 6;
pub(super) const FILESYSTEM_BUSY_QUERY: u8 = 7;
pub(super) const VOLUME_QUERY: u8 = 8;
pub(super) const VOLUME_CACHE_QUERY: u8 = 18;
pub(super) fn query(opcode: u8) -> bool {
    matches!(opcode, QUERY | FILESYSTEM_BUSY_QUERY | VOLUME_QUERY | VOLUME_CACHE_QUERY)
}
pub(super) const REPLY: u16 = 0x0312;
const PREFIX: usize = 40; // request digest and applied index; zero index means no authorized snapshot
const ROW: usize = 34; // holder, incarnation, serial, access, recall requested
pub(super) fn valid_len(len: usize) -> bool {
    (PREFIX..=PREFIX + ROW * MAX_HOLDERS).contains(&len) && (len - PREFIX).is_multiple_of(ROW)
}
pub(super) fn encode(hash: [u8; 32], view: Option<&WriterWait>, cache_query: bool) -> Vec<u8> {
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
            b.push(u8::from(r.recall_requested) | (u8::from(cache_query && r.peer_cache_charged) << 1));
        }
    }
    b
}
fn decode(b: &[u8], ticket: Nz, slots: Option<u8>) -> io::Result<Option<WriterWait>> {
    if !valid_len(b.len()) {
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
        let flags = r[33];
        let peer_cache_charged = flags & 2 != 0;
        if flags > if slots.is_some() { 3 } else { 1 } || (peer_cache_charged && r[32] != 1) {
            return Err(bad());
        }
        blockers.push(BlockingGrant {
            holder: r[..16].try_into().unwrap(),
            incarnation: nz(r, 16)?,
            serial: nz(r, 24)?,
            mode: match r[32] {
                1 => Access::Read,
                2 => Access::Write,
                _ => return Err(bad()),
            },
            recall_requested: flags & 1 != 0,
            peer_cache_charged,
        });
    }
    if let Some(limit) = slots {
        if blockers.iter().filter(|row| row.peer_cache_charged).count() > usize::from(limit) {
            return Err(bad());
        }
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
    ) -> io::Result<WriterWait> {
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
    ) -> io::Result<WriterWait> {
        if !self.domain.canonical_volume()
            || (scope.pool, scope.dataset) != (self.domain.pool, self.domain.dataset)
        {
            return Err(bad());
        }
        let slots = self.domain.peer_cache_slots;
        let op = if slots.is_some() { VOLUME_CACHE_QUERY } else { VOLUME_QUERY };
        decode(
            &self.acquire_exchange(id, scope, op, Nz::MIN.get(), Some(roster)).await?,
            Nz::MIN,
            slots,
        )?
        .ok_or_else(|| io::Error::other("no applied reservation position"))
    }

    /// Inspect committed reservations after a denied filesystem write attempt.
    /// A failed call is unknown; a successful snapshot grants no access.
    pub async fn filesystem_busy_reservations(
        &self,
        id: u64,
        h: &Holder,
        attempt: Nz,
    ) -> io::Result<Option<WriterWait>> {
        if !self.domain.filesystem {
            return Err(bad());
        }
        let scope = self.holder_scope(h)?;
        decode(
            &self
                .acquire_exchange(id, scope, FILESYSTEM_BUSY_QUERY, attempt.get(), None)
                .await?,
            Nz::MIN,
            None,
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
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capped_status_keeps_recall_and_charge_distinct() {
        let t = Nz::MIN;
        let mut v = WriterWait { applied_index: t, blockers: vec![BlockingGrant {
            holder: [1; 16], incarnation: t, serial: t, mode: Access::Read,
            recall_requested: true, peer_cache_charged: true,
        }] };
        let wire = encode([1; 32], Some(&v), true);
        assert_eq!(decode(&wire, t, Some(1)).unwrap(), Some(v.clone()));
        assert!(decode(&wire, t, None).is_err());
        assert!(decode(&wire, t, Some(0)).is_err());
        let mut bad = wire.clone();
        bad[PREFIX + 32] = 2;
        assert!(decode(&bad, t, Some(1)).is_err());
        let old = encode([1; 32], Some(&v), false);
        v.blockers[0].peer_cache_charged = false;
        assert_eq!(decode(&old, t, None).unwrap(), Some(v));
    }

    #[test]
    fn bounded_status_is_distinct_from_absent_or_malformed() {
        let t = Nz::new(9).unwrap();
        let mut b = encode([0; 32], None, false);
        assert_eq!(decode(&b, t, None).unwrap(), None);
        b.extend([0; ROW]);
        assert!(decode(&b, t, None).is_err());
        let row = BlockingGrant {
            holder: [2; 16],
            incarnation: Nz::MIN,
            serial: t,
            mode: Access::Write,
            recall_requested: false,
            peer_cache_charged: false,
        };
        let v = WriterWait {
            applied_index: t,
            blockers: vec![row; MAX_HOLDERS],
        };
        let b = encode([7; 32], Some(&v), false);
        assert_eq!(decode(&b, t, None).unwrap(), Some(v));
        assert!(!valid_len(b.len() + ROW));
        assert!(!valid_len(b.len() - 1));
        assert!(!valid_len(usize::MAX));
        for (i, x) in [
            (32, 8),
            (PREFIX + 16, 0),
            (PREFIX + 24, 0),
            (PREFIX + 32, 0),
            (PREFIX + 33, 2),
        ] {
            let mut bad = b.clone();
            bad[i] = x;
            assert!(decode(&bad, t, None).is_err());
        }
    }
}
