// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Allocation-free field readers and writers for the ordinary placement receipt format.
pub(crate) const MAGIC_V1: &[u8; 8] = b"TFSPRC1\0";
pub(crate) const MAGIC_V2: &[u8; 8] = b"TFSPRC2\0";
pub(crate) const MAGIC_V3: &[u8; 8] = b"TFSPRC3\0";

pub(crate) struct ReceiptCursor<'a> {
    rest: &'a [u8],
}

impl<'a> ReceiptCursor<'a> {
    pub(crate) const fn new(raw: &'a [u8]) -> Self {
        Self { rest: raw }
    }
    pub(crate) fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (value, rest) = self.rest.split_at_checked(len)?;
        self.rest = rest;
        Some(value)
    }
    pub(crate) fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    pub(crate) fn is_finished(&self) -> bool {
        self.rest.is_empty()
    }

    pub(crate) fn prefix(&mut self) -> Option<Prefix> {
        let magic = self.take(8)?;
        if magic != MAGIC_V1 && magic != MAGIC_V2 && magic != MAGIC_V3 {
            return None;
        }
        Some(Prefix {
            replay: magic == MAGIC_V3,
            key: self.array()?,
            epoch: u64::from_le_bytes(self.array()?),
            generation: if magic == MAGIC_V1 {
                0
            } else {
                u64::from_le_bytes(self.array()?)
            },
            domain: self.u8()?,
            policy: self.array()?,
            payload_len: u64::from_le_bytes(self.array()?),
            shard_len: u32::from_le_bytes(self.array()?),
            digest: self.array()?,
            width: u16::from_le_bytes(self.array()?),
        })
    }

    pub(crate) fn target(&mut self) -> Option<Target> {
        Some(Target {
            index: u32::from_le_bytes(self.array()?),
            guid: self.array()?,
            shard: u16::from_le_bytes(self.array()?),
            role: self.u8()?,
            digest: self.array()?,
        })
    }

    pub(crate) fn replay(&mut self) -> Option<Replay<'a>> {
        let mut scalars = [0; 6];
        for number in &mut scalars {
            *number = u64::from_le_bytes(self.array()?);
        }
        let n = self.u8()?;
        let policy = self.take(usize::from(n))?;
        let domain = self.u8()?;
        let separates = match self.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let width = u16::from_le_bytes(self.array()?);
        Some(Replay {
            scalars,
            policy,
            domain,
            separates,
            width,
        })
    }

    pub(crate) fn replay_target(&mut self) -> Option<ReplayTarget> {
        Some(ReplayTarget {
            slot: u16::from_le_bytes(self.array()?),
            shard: u16::from_le_bytes(self.array()?),
            role: self.u8()?,
            device: u64::from_le_bytes(self.array()?),
            domain: u64::from_le_bytes(self.array()?),
        })
    }
}

pub(crate) struct Prefix {
    pub(crate) replay: bool,
    pub(crate) key: [u8; 32],
    pub(crate) epoch: u64,
    pub(crate) generation: u64,
    pub(crate) domain: u8,
    pub(crate) policy: [u8; 3],
    pub(crate) payload_len: u64,
    pub(crate) shard_len: u32,
    pub(crate) digest: [u8; 32],
    pub(crate) width: u16,
}

pub(crate) struct Target {
    pub(crate) index: u32,
    pub(crate) guid: [u8; 16],
    pub(crate) shard: u16,
    pub(crate) role: u8,
    pub(crate) digest: [u8; 32],
}

pub(crate) struct Replay<'a> {
    pub(crate) scalars: [u64; 6],
    pub(crate) policy: &'a [u8],
    pub(crate) domain: u8,
    pub(crate) separates: bool,
    pub(crate) width: u16,
}

pub(crate) struct ReplayTarget {
    pub(crate) slot: u16,
    pub(crate) shard: u16,
    pub(crate) role: u8,
    pub(crate) device: u64,
    pub(crate) domain: u64,
}

/// Emit the existing v3 placement receipt transcript. The caller owns the
/// buffer and checks that the replay policy and row counts fit the wire.
pub(crate) struct ReceiptEncoder<F>(pub(crate) F);

impl<F: FnMut(&[u8])> ReceiptEncoder<F> {
    pub(crate) fn prefix(&mut self, p: Prefix) {
        let put = &mut self.0;
        put(MAGIC_V3);
        put(&p.key);
        put(&p.epoch.to_le_bytes());
        put(&p.generation.to_le_bytes());
        put(&[p.domain]);
        put(&p.policy);
        put(&p.payload_len.to_le_bytes());
        put(&p.shard_len.to_le_bytes());
        put(&p.digest);
        put(&p.width.to_le_bytes());
    }

    pub(crate) fn target(&mut self, t: Target) {
        let put = &mut self.0;
        put(&t.index.to_le_bytes());
        put(&t.guid);
        put(&t.shard.to_le_bytes());
        put(&[t.role]);
        put(&t.digest);
    }

    pub(crate) fn replay(&mut self, r: Replay<'_>) {
        let put = &mut self.0;
        for field in r.scalars {
            put(&field.to_le_bytes());
        }
        put(&[r.policy.len() as u8]);
        put(r.policy);
        put(&[r.domain, u8::from(r.separates)]);
        put(&r.width.to_le_bytes());
    }

    pub(crate) fn replay_target(&mut self, t: ReplayTarget) {
        let put = &mut self.0;
        put(&t.slot.to_le_bytes());
        put(&t.shard.to_le_bytes());
        put(&[t.role]);
        put(&t.device.to_le_bytes());
        put(&t.domain.to_le_bytes());
    }

    pub(crate) fn seal(&mut self, digest: &[u8; 32]) {
        (self.0)(digest);
    }
}
