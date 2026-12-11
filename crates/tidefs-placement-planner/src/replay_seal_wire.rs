// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! BLAKE3 transcript shared by placement replay writers and readers.
use super::blake3;

pub(crate) struct Seal(blake3::Hasher);

impl Seal {
    pub(crate) fn new() -> Self {
        Self(blake3::Hasher::new_derive_key(
            "TideFS PlacementReplayReceipt v1",
        ))
    }

    pub(crate) fn prefix(
        &mut self,
        scalars: [u64; 6],
        policy: &[u8],
        domain: u8,
        separates: bool,
        targets: u64,
    ) {
        for field in scalars {
            self.0.update(&field.to_le_bytes());
        }
        self.0.update(policy);
        self.0.update(&[domain, u8::from(separates)]);
        self.0.update(&targets.to_le_bytes());
    }

    pub(crate) fn target(&mut self, slot: u16, shard: u16, role: u8, device: u64, domain: u64) {
        self.0.update(&slot.to_le_bytes());
        self.0.update(&shard.to_le_bytes());
        self.0.update(&[role]);
        self.0.update(&device.to_le_bytes());
        self.0.update(&domain.to_le_bytes());
    }

    pub(crate) fn finish(&self) -> [u8; 32] {
        *self.0.finalize().as_bytes()
    }
}
