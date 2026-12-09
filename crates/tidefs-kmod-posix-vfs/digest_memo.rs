// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Cache a pure function result within one native edit. Each digest caller
//! still supplies fresh bytes and makes its own authentication decision.

const SECTOR: usize = 4096;
const SLOTS: usize = 32;
const ENTRY: usize = SECTOR + 32;
pub(super) const BYTES: usize = SLOTS * ENTRY;

pub(super) struct Memo<'a> {
    slots: &'a mut [[u8; ENTRY]],
    seen: u32,
}

impl<'a> Memo<'a> {
    pub(super) fn new(bytes: &'a mut [u8]) -> Self {
        let slots = bytes.as_chunks_mut::<ENTRY>().0;
        Self { slots, seen: 0 }
    }

    pub(super) fn hash(
        &mut self,
        fresh: &[u8],
        digest: impl FnOnce(&[u8]) -> [u8; 32],
    ) -> [u8; 32] {
        if fresh.len() != SECTOR || self.slots.len() != SLOTS {
            return digest(fresh);
        }
        // Sample only to pick a slot. The full byte comparison below is the
        // only cache-hit test, including frame padding and descriptor fields.
        let mut sample = 0u64;
        for at in [8, 24, 32, 40, 48, 64, 128, 512, 2048, 3584, 4088] {
            let word = u64::from_le_bytes(fresh[at..at + 8].try_into().unwrap());
            sample = (sample.rotate_left(13) ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        let slot = (sample >> (64 - SLOTS.trailing_zeros())) as usize;
        let bit = 1u32 << slot;
        let (image, saved) = self.slots[slot].split_at_mut(SECTOR);
        if self.seen & bit != 0 && image == fresh {
            return saved.try_into().unwrap();
        }
        let result = digest(fresh);
        image.copy_from_slice(fresh);
        saved.copy_from_slice(&result);
        self.seen |= bit;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    #[test]
    fn full_bytes_and_fresh_call_scope() {
        let mut space = vec![0; BYTES];
        let calls = Cell::new(0);
        let digest = |bytes: &[u8]| {
            calls.set(calls.get() + 1);
            [bytes[1023]; 32]
        };
        let mut a = [0; SECTOR];
        let mut m = Memo::new(&mut space);
        assert_eq!(m.hash(&a, digest), [0; 32]);
        assert_eq!(m.hash(&a, digest), [0; 32]);
        assert_eq!(calls.get(), 1);
        a[1023] = 9; // Deliberate collision in the slot selector.
        assert_eq!(m.hash(&a, digest), [9; 32]);
        assert_eq!(calls.get(), 2);
        assert_eq!(Memo::new(&mut space).hash(&a, digest), [9; 32]);
        assert_eq!(calls.get(), 3);
        assert_eq!(Memo::new(&mut []).hash(&a, digest), [9; 32]);
        assert_eq!(calls.get(), 4);
        assert_eq!(Memo::new(&mut space).hash(&a[..2048], digest), [9; 32]);
        assert_eq!(calls.get(), 5);
    }
}
