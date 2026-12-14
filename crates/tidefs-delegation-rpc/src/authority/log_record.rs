// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Payload of one already framed, authenticated pool-log entry, NOT a client RPC.
use super::*;

const CACHED_READ: u8 = 14;
const DISK_READ: u8 = 15;
const BOTH_READ: u8 = 16;
const SURRENDER_DISK: u8 = 17;

impl ReservationCommand {
    pub fn belongs_to(&self, pool: [u8; 16], dataset: [u8; 16]) -> bool {
        (self.pool, self.dataset) == (pool, dataset)
    }
    /// Structural check for a pool log append; not evidence of commitment or authentication.
    pub fn valid_payload(pool: [u8; 16], dataset: [u8; 16], canonical_volume: bool, b: &[u8]) -> bool {
        Self::valid_with_tiers(pool, dataset, canonical_volume, CacheTiers::None, b)
    }
    /// Structural check for a canonical volume with an explicit RAM budget.
    pub fn valid_budgeted_payload(pool: [u8; 16], dataset: [u8; 16], b: &[u8]) -> bool {
        Self::valid_with_tiers(pool, dataset, true, CacheTiers::Ram, b)
    }

    pub fn valid_with_tiers(pool: [u8; 16], dataset: [u8; 16], canonical_volume: bool, available: CacheTiers, b: &[u8]) -> bool {
        Self::decode(b).is_some_and(|c| c.belongs_to(pool, dataset)
            && (!c.requires_block() || canonical_volume)
            && available.allows(c.requested_tiers()))
    }

    /// Identify the opcode only; callers still validate the complete record.
    pub fn is_disk_surrender_payload(record: &[u8]) -> bool {
        record.starts_with(b"TDLG\x01") && record.get(5) == Some(&SURRENDER_DISK)
    }

    pub(super) fn requested_tiers(&self) -> CacheTiers {
        match &self.action {
            Action::Try(_, _, _, tiers) => *tiers,
            Action::SurrenderDisk(..) => CacheTiers::Disk,
            _ => CacheTiers::None,
        }
    }

    /// Identify the operation without granting any authority to apply it.
    pub fn is_maintenance_resume_payload(record: &[u8]) -> bool {
        Self::decode(record).is_some_and(|c| matches!(c.action, Action::ResumeMaintenance(_)))
    }

    pub fn requires_block(&self) -> bool {
        matches!(&self.action, Action::Retire(_) | Action::EnterMaintenance(_) | Action::ResumeMaintenance(_) | Action::SurrenderDisk(..))
    }
    pub fn log_payload(&self) -> Vec<u8> {
        let kind = match &self.action {
            Action::Try(_, Access::Read, _, CacheTiers::None) => 7,
            Action::Try(_, Access::Write, _, CacheTiers::None) => 8,
            Action::Try(_, _, _, CacheTiers::Ram) => CACHED_READ,
            Action::Try(_, _, _, CacheTiers::Disk) => DISK_READ,
            Action::Try(_, _, _, CacheTiers::Both) => BOTH_READ,
            Action::Queue(..) => 9,
            Action::Withdraw(..) => 10,
            Action::Retire(_) => 11,
            Action::EnterMaintenance(_) => 12,
            Action::ResumeMaintenance(_) => 13,
            Action::Read(_) => 1,
            Action::Wait(_) => 2,
            Action::Cancel(_) => 3,
            Action::Activate(_) => 4,
            Action::Recall { .. } => 5,
            Action::Release(_) => 6,
            Action::SurrenderDisk(..) => SURRENDER_DISK,
        };
        let mut b = b"TDLG".to_vec();
        b.extend([1, kind, 0, 0]);
        b.extend(self.pool);
        b.extend(self.dataset);
        b.extend(self.base.to_le_bytes());
        let owner = |b: &mut Vec<u8>, s: Scope| {
            b.extend(s.holder);
            b.extend(s.incarnation.get().to_le_bytes());
        };
        match &self.action {
            Action::Try(c, _, seq, _) | Action::Queue(c, seq) | Action::Withdraw(c, seq) => {
                owner(&mut b, c.scope);
                b.extend(seq.get().to_le_bytes());
                b.extend(c.leaf.as_ref());
            }
            Action::SurrenderDisk(c, grant) => {
                owner(&mut b, c.scope);
                b.extend(grant.get().to_le_bytes());
                b.extend(c.leaf.as_ref());
            }
            Action::Read(c) | Action::Wait(c) | Action::Retire(c) => {
                owner(&mut b, c.scope);
                b.extend(c.leaf.as_ref());
            }
            Action::Cancel(i) | Action::Activate(i) | Action::ResumeMaintenance(i) => b.extend(i.get().to_le_bytes()),
            Action::EnterMaintenance(revision) => b.extend(revision.to_le_bytes()),
            Action::Recall { scope, grant } => {
                owner(&mut b, *scope);
                b.extend(grant.get().to_le_bytes());
            }
            Action::Release(p) => {
                let r = &p.recall;
                owner(&mut b, r.scope);
                for i in [r.grant, r.term, r.config, r.correlation] {
                    b.extend(i.get().to_le_bytes());
                }
                b.extend(p.holder_leaf.as_ref());
            }
        }
        b
    }
    fn decode(mut b: &[u8]) -> Option<Self> {
        fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
            let (v, rest) = b.split_at_checked(N)?;
            *b = rest;
            v.try_into().ok()
        }
        fn nz(b: &mut &[u8]) -> Option<Nz> {
            Nz::new(u64::from_le_bytes(take(b)?))
        }
        fn leaf(b: &mut &[u8]) -> Option<CertificateDer<'static>> {
            if b.is_empty() || b.len() > MAX_LEAF {
                return None;
            };
            Some(std::mem::take(b).to_vec().into())
        }
        if take::<5>(&mut b)? != *b"TDLG\x01" {
            return None;
        }
        let [kind, 0, 0] = take(&mut b)? else {
            return None;
        };
        let pool = take(&mut b)?;
        let dataset = take(&mut b)?;
        let base = u64::from_le_bytes(take(&mut b)?);
        let owner = |b: &mut &[u8]| {
            Some(Scope {
                pool,
                dataset,
                holder: take(b)?,
                incarnation: nz(b)?,
            })
        };
        let action = match kind {
            1 | 2 | 11 if kind != 11 || base == 0 => {
                let c = EnrolledHolder {
                    scope: owner(&mut b)?,
                    leaf: leaf(&mut b)?,
                };
                match kind {
                    1 => Action::Read(c),
                    2 => Action::Wait(c),
                    _ => Action::Retire(c),
                }
            }
            9 | 10 if base == 0 => {
                let scope = owner(&mut b)?;
                let seq = nz(&mut b)?;
                let c = EnrolledHolder {
                    scope,
                    leaf: leaf(&mut b)?,
                };
                if kind == 9 {
                    Action::Queue(c, seq)
                } else {
                    Action::Withdraw(c, seq)
                }
            }
            7 | 8 | CACHED_READ | DISK_READ | BOTH_READ if base == 0 => {
                let scope = owner(&mut b)?;
                let seq = nz(&mut b)?;
                Action::Try(
                    EnrolledHolder {
                        scope,
                        leaf: leaf(&mut b)?,
                    },
                    if kind != 8 {
                        Access::Read
                    } else {
                        Access::Write
                    },
                    seq,
                    CacheTiers::new(matches!(kind, CACHED_READ | BOTH_READ), matches!(kind, DISK_READ | BOTH_READ)),
                )
            }
            12 if base == 0 => Action::EnterMaintenance(u64::from_le_bytes(take(&mut b)?)),
            13 if base == 0 => Action::ResumeMaintenance(nz(&mut b)?),
            SURRENDER_DISK if base == 0 => {
                let scope = owner(&mut b)?;
                let grant = nz(&mut b)?;
                Action::SurrenderDisk(EnrolledHolder { scope, leaf: leaf(&mut b)? }, grant)
            }
            3 => Action::Cancel(nz(&mut b)?),
            4 => Action::Activate(nz(&mut b)?),
            5 => Action::Recall {
                scope: owner(&mut b)?,
                grant: nz(&mut b)?,
            },
            6 => Action::Release(PendingRecall {
                recall: Recall {
                    scope: owner(&mut b)?,
                    grant: nz(&mut b)?,
                    term: nz(&mut b)?,
                    config: nz(&mut b)?,
                    correlation: nz(&mut b)?,
                },
                holder_leaf: leaf(&mut b)?,
            }),
            _ => return None,
        };
        b.is_empty().then_some(Self {
            pool,
            dataset,
            base,
            action,
        })
    }
}
impl Reservations {
    /// Recovery / follower entry point. The caller must establish the exact log
    /// prefix and integrity of the whole record; it cannot reauthenticate the
    /// original TLS peer here. Never expose this interface to network clients.
    pub fn apply_committed_payload(
        &mut self,
        pos: LogPosition,
        root: [u8; 32],
        record: &[u8],
    ) -> Result<Decision, ApplyError> {
        let c = ReservationCommand::decode(record).ok_or(ApplyError::InvalidRecord)?;
        self.apply_committed(pos, root, Some(&c))
    }
}
