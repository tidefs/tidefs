// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Allocation-free field readers and writers for the ordinary placement receipt format.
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
        if self.take(8)? != MAGIC_V3 {
            return None;
        }
        Some(Prefix {
            key: self.array()?,
            epoch: u64::from_le_bytes(self.array()?),
            generation: u64::from_le_bytes(self.array()?),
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

    pub(crate) fn replay(&mut self) -> Option<Replay> {
        Some(Replay {
            per_target_bytes: u64::from_le_bytes(self.array()?),
            seed: u64::from_le_bytes(self.array()?),
            separates: match self.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            },
        })
    }

    pub(crate) fn replay_domain(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.array()?))
    }

}

pub(crate) struct Prefix {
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

pub(crate) struct Replay {
    pub(crate) per_target_bytes: u64,
    pub(crate) seed: u64,
    pub(crate) separates: bool,
}

/// The prefix, locator rows, replay-only fields, failure domains and seal.
/// Both admission and the kernel reader use the encoder's geometry.
pub(crate) const fn wire_size(width: u64) -> u64 {
    106 + 55 * width + 17 + 8 * width + 32
}

/// Emit the existing v3 placement receipt transcript. The caller owns the
/// buffer and checks that the row count fits the wire.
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

    pub(crate) fn replay(&mut self, replay: Replay) {
        let put = &mut self.0;
        put(&replay.per_target_bytes.to_le_bytes());
        put(&replay.seed.to_le_bytes());
        put(&[u8::from(replay.separates)]);
    }

    pub(crate) fn replay_domain(&mut self, domain: u64) {
        (self.0)(&domain.to_le_bytes());
    }

    pub(crate) fn seal(&mut self, digest: &[u8; 32]) {
        (self.0)(digest);
    }
}
