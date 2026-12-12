// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Allocation-free input to the keyed ordinary filesystem root authenticator.

// Keep this module independent of the userspace types and the hash provider.
// A native consumer must obtain the authorized key separately and verify the
// exact selected dataset root before it uses either dependency digest.
const DOMAIN: &[u8] = b"tidefs.local-filesystem.root-authentication.bound-manifest-root";

pub(crate) struct RootTranscript<'a> {
    pub format_version: u16,
    pub record_version: u16,
    pub algorithm_suite: u16,
    pub policy_epoch: u64,
    pub slot: u64,
    pub transaction: u64,
    pub generation: u64,
    pub next_inode: u64,
    pub inode_count: u64,
    pub superblock_checksum: u64,
    pub manifest_checksum: u64,
    pub manifest_entries: u64,
    pub superblock_digest: &'a [u8; 32],
    pub manifest_digest: &'a [u8; 32],
}

impl RootTranscript<'_> {
    pub(crate) fn feed(&self, mut update: impl FnMut(&[u8])) {
        update(DOMAIN);
        update(&self.format_version.to_le_bytes());
        update(&self.record_version.to_le_bytes());
        update(&self.algorithm_suite.to_le_bytes());
        update(&self.policy_epoch.to_le_bytes());
        update(&self.slot.to_le_bytes());
        update(&self.transaction.to_le_bytes());
        update(&self.generation.to_le_bytes());
        update(&self.next_inode.to_le_bytes());
        update(&self.inode_count.to_le_bytes());
        update(&self.superblock_checksum.to_le_bytes());
        update(&self.manifest_checksum.to_le_bytes());
        update(&self.manifest_entries.to_le_bytes());
        update(self.superblock_digest);
        update(self.manifest_digest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixed independent byte layout: all numeric input bytes differ in
    // order, so swapping same-width fields cannot preserve the transcript.
    #[test]
    fn current_root_authentication_transcript() {
        let sb = [0x81; 32];
        let manifest = [0x42; 32];
        let t = RootTranscript {
            format_version: 0x0201,
            record_version: 0x0403,
            algorithm_suite: 0x0605,
            policy_epoch: 0x0e0d0c0b0a090807,
            slot: 0x161514131211100f,
            transaction: 0x1e1d1c1b1a191817,
            generation: 0x262524232221201f,
            next_inode: 0x2e2d2c2b2a292827,
            inode_count: 0x363534333231302f,
            superblock_checksum: 0x3e3d3c3b3a393837,
            manifest_checksum: 0x464544434241403f,
            manifest_entries: 0x4e4d4c4b4a494847,
            superblock_digest: &sb,
            manifest_digest: &manifest,
        };
        let mut actual = Vec::new();
        t.feed(|block| actual.extend_from_slice(block));
        let mut expected =
            b"tidefs.local-filesystem.root-authentication.bound-manifest-root".to_vec();
        expected.extend(1u8..=78);
        expected.extend_from_slice(&sb);
        expected.extend_from_slice(&manifest);
        assert_eq!(actual, expected);
    }
}
