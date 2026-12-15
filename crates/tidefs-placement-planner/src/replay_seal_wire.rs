// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! BLAKE3 transcript shared by placement replay writers and readers.
use super::blake3;

const CONTEXT: &str = "TideFS PlacementReplayReceipt v1";
const SINGLETON_BYTES: usize = 6 * 8 + 2 + 2 + 8 + 2 + 2 + 1 + 8 + 8;

fn prefix(
    mut feed: impl FnMut(&[u8]), scalars: [u64; 6], policy: &[u8],
    domain: u8, separates: bool, targets: u64,
) {
    for field in scalars {
        feed(&field.to_le_bytes());
    }
    feed(policy);
    feed(&[domain, u8::from(separates)]);
    feed(&targets.to_le_bytes());
}

fn target(mut feed: impl FnMut(&[u8]), slot: u16, shard: u16, role: u8, device: u64, domain: u64) {
    feed(&slot.to_le_bytes());
    feed(&shard.to_le_bytes());
    feed(&[role]);
    feed(&device.to_le_bytes());
    feed(&domain.to_le_bytes());
}

/// Exact one-target singleton transcript used by ordinary kernel admission.
/// It is one BLAKE3 chunk, so no streaming frontier is needed.
#[allow(dead_code)] // The general userspace planner streams the same fields.
#[inline(never)]
pub(crate) fn singleton(
    scalars: [u64; 6], policy: [u8; 2], domain: u8, separates: bool,
    device: u64, target_domain: u64,
) -> [u8; 32] {
    let mut bytes = [0; SINGLETON_BYTES];
    let mut at = 0;
    let mut feed = |field: &[u8]| {
        bytes[at..at + field.len()].copy_from_slice(field);
        at += field.len();
    };
    prefix(&mut feed, scalars, &policy, domain, separates, 1);
    target(feed, 0, 0, 0, device, target_domain);
    debug_assert_eq!(at, SINGLETON_BYTES);
    blake3::derive_key(CONTEXT, &bytes)
}

pub(crate) struct Seal(blake3::Hasher);

impl Seal {
    pub(crate) fn new() -> Self {
        Self(blake3::Hasher::new_derive_key(CONTEXT))
    }

    pub(crate) fn prefix(
        &mut self,
        scalars: [u64; 6],
        policy: &[u8],
        domain: u8,
        separates: bool,
        targets: u64,
    ) {
        prefix(|field| { self.0.update(field); }, scalars, policy, domain, separates, targets);
    }

    pub(crate) fn target(&mut self, slot: u16, shard: u16, role: u8, device: u64, domain: u64) {
        target(|field| { self.0.update(field); }, slot, shard, role, device, domain);
    }

    pub(crate) fn finish(&self) -> [u8; 32] {
        *self.0.finalize().as_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singleton_matches_streaming_wire_and_binds_target_domain() {
        let scalars = [11, 12, 13, 14, 15, 16];
        let policy = [0, 1];
        let mut streamed = Seal::new();
        streamed.prefix(scalars, &policy, 0, true, 1);
        streamed.target(0, 0, 0, 17, 18);
        assert_eq!(singleton(scalars, policy, 0, true, 17, 18), streamed.finish());
        assert_ne!(singleton(scalars, policy, 0, true, 17, 19), streamed.finish());
    }
}
