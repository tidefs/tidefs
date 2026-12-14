// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_canonical_frame::overwrite_arena::SELECTOR_OFFSETS;

const ID: Identity = Identity {
    pool: [11; 16],
    member: [22; 16],
};
const DATASET: DatasetId = DatasetId([33; 16]);
const KEY: Digest = [44; 32];

struct Image {
    root: tempfile::TempDir,
    file: File,
    window: Window,
    base: [u8; FRAME_BYTES],
}

impl Image {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let locks = root.path().join("locks");
        std::fs::create_dir(&locks).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locks, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.path().join("member");
        let key = layout_key(&KEY);
        let prior =
            fixture::create_layout(&path, ID, DATASET, &key, (8, false, false), LAYOUT).unwrap();
        let member = open_layout(&path, &locks, ID, true, LAYOUT).unwrap();
        let base = base_frame(&member, &member.format.selector_key(&key), prior).unwrap();
        let window = arm(&member, &key).unwrap();
        let file = member.file.try_clone().unwrap();
        member.finish().unwrap();
        Self {
            root,
            file,
            window,
            base,
        }
    }

    fn write(&self, image: &[u8], offset: u64) {
        self.file.write_all_at(image, offset).unwrap();
    }

    fn pair(&self, index: usize, image: &[u8]) {
        for copy in 0..2 {
            self.write(image, self.window.offset(index, copy));
        }
        self.file.sync_data().unwrap();
    }

    fn record(&self, index: usize, prev: Digest, old: u8, new: u8, version: u64) -> Vec<u8> {
        let mut bytes = vec![0; IMAGE];
        self.window.empty(index, &mut bytes);
        put(&mut bytes, 48, 1);
        bytes[64..96].copy_from_slice(&prev);
        bytes[96..128].copy_from_slice(blake3::hash(&vec![old; BODY]).as_bytes());
        put(&mut bytes, 128, version);
        bytes[FRAME_BYTES..].fill(new);
        self.window.seal(&mut bytes);
        bytes
    }

    fn records(&self) -> [Vec<u8>; 2] {
        let first = self.record(0, self.window.choice.root.digest, b'A', b'X', 1);
        let second = self.record(1, field(&first, TAG), b'X', b'Y', 2);
        [first, second]
    }

    fn check(&self, expected: Option<(usize, u8)>) {
        self.file.sync_data().unwrap();
        let path = self.root.path().join("member");
        let locks = self.root.path().join("locks");
        let mut exact = Vec::new();
        let result = recover(&path, &locks, ID, DATASET, &KEY, &mut exact);
        if let Some((count, first)) = expected {
            assert_eq!(result.unwrap(), count);
            let expected = [first, b'B', b'C', b'A', b'B', b'C'];
            assert_eq!(exact.len(), BODY * expected.len());
            for (bytes, value) in exact.chunks_exact(BODY).zip(expected) {
                assert!(bytes.iter().all(|&b| b == value));
            }
        } else {
            assert!(result.is_err() && exact.is_empty());
        }
        assert!(!locks.join(hex_uuid(&ID.pool)).exists());
    }
}

#[test]
#[ignore = "root on a disposable Linux guest"]
fn authenticated_prefix_and_erasure() {
    let image = Image::new();
    image.check(Some((0, b'A')));
    let [first, second] = image.records();
    // One complete copy can supply a lost reply. Two compatible positions
    // must apply in order, even to the same grain.
    image.write(&first, image.window.offset(0, 0));
    image.check(Some((1, b'X')));
    image.pair(1, &second);
    image.check(Some((2, b'Y')));
    let changed = [b'!'];
    image.write(&changed, image.window.offset(0, 0) + FRAME_BYTES as u64);
    image.check(None); // Other copy was exactly empty, not exact payload.
    image.write(&first, image.window.offset(0, 1));
    image.check(Some((2, b'Y')));
    image.write(&changed, image.window.offset(0, 1) + FRAME_BYTES as u64);
    image.check(None); // Two damaged copies cannot masquerade as empty.
}

#[test]
#[ignore = "root on a disposable Linux guest"]
fn authentic_conflicts_and_wrong_operand_refuse() {
    let image = Image::new();
    let [first, second] = image.records();
    image.pair(1, &second);
    image.check(None); // Gap before the second authentic record.
    image.pair(0, &first);
    image.check(Some((2, b'Y')));
    for (offset, val) in [(64, 0x11), (96, 0x22), (128, 0x33), (40, 0x44), (8, 0x55)] {
        let mut changed = second.clone();
        assert_ne!(changed[offset], val);
        changed[offset] = val;
        image.window.seal(&mut changed);
        image.pair(1, &changed);
        image.check(None);
    }
    image.pair(1, &second);
    let alternate = image.record(1, field(&first, TAG), b'X', b'Z', 2);
    image.write(&alternate, image.window.offset(1, 0));
    image.check(None); // Both fully authentic, conflicting images.
}

#[test]
#[ignore = "root on a disposable Linux guest"]
fn selected_bank_and_armed_binding_are_exact() {
    let image = Image::new();
    let [first, second] = image.records();
    image.pair(0, &first);
    image.pair(1, &second);
    let mut before = [0; FRAME_BYTES];
    let selector = SELECTOR_OFFSETS[2];
    image.file.read_exact_at(&mut before, selector).unwrap();
    for offset in SELECTOR_OFFSETS[..2].iter().copied() {
        image.write(&image.base, offset);
    }
    image.check(Some((0, b'A'))); // New witness, old normal copies.
    image.write(&before, SELECTOR_OFFSETS[0]);
    image.check(Some((2, b'Y'))); // One direct successor is sufficient.
    let mut desc = [0; FRAME_BYTES];
    let descriptor = page(BANK_START);
    image.file.read_exact_at(&mut desc, descriptor).unwrap();
    image.write(&[b'!'], descriptor + 216);
    image.check(None); // A damaged selected descriptor is not an older root.
    image.write(&desc, descriptor);
    image.check(Some((2, b'Y')));
    let mut stale = vec![0; IMAGE];
    image.window.empty(0, &mut stale);
    stale[8] ^= 1;
    image.window.seal(&mut stale);
    image.pair(0, &stale);
    image.check(None); // Authentic empty with a stale binding is not absence.
}

#[test]
#[ignore = "root on a disposable Linux guest"]
fn half_arm_and_inactive_bank_are_not_candidates() {
    let image = Image::new();
    let [first, _] = image.records();
    let unused_bank = image.window.offset(0, 0) + BANK_PAGES * FRAME_BYTES as u64;
    image.write(&first, unused_bank);
    image.check(Some((0, b'A')));
    image.write(&[b'!'], image.window.offset(1, 1));
    image.check(None); // One empty and a half-armed copy do not end the tail.
    for offset in SELECTOR_OFFSETS[..2].iter().copied() {
        image.write(&image.base, offset);
    }
    image.check(Some((0, b'A'))); // An unselected arm has no authority.
}
