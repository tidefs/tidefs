// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Remember authenticated local data only to compare against a *fresh, complete*
//! read. No lookup can supply data or say a placement is reachable.
use super::{verify, FrameError, FramePlacement, FRAME_BYTES};
use std::sync::Mutex;

// At most 8 MiB of image bytes per active plain block writer. Ordinals keep a
// contiguous volume working set together even when its physical slots move.
const SLOTS: usize = 2048;
struct Entry {
    placement: FramePlacement,
    image: [u8; FRAME_BYTES],
}
#[derive(Default)]
pub(super) struct Witnesses(Mutex<Vec<Option<Box<Entry>>>>);

impl Witnesses {
    pub(super) fn check(
        &self,
        p: &FramePlacement,
        seen: &[u8; FRAME_BYTES],
    ) -> Result<(), FrameError> {
        let verify_seen = || verify(&p.frame, seen).map(|_| ());
        let Ok(mut slots) = self.0.try_lock() else {
            return verify_seen();
        };
        let i = (p.frame.key.ordinal % SLOTS as u64) as usize;
        if let Some(Some(entry)) = slots.get(i) {
            if entry.placement == *p && &entry.image == seen {
                return Ok(());
            }
        }
        // A collision, slot reuse, or any changed byte takes the ordinary path,
        // including its exact diagnostic. Never remember a rejected image.
        verify_seen()?;
        if slots.len() <= i {
            slots.resize_with(i + 1, || None);
        }
        match &mut slots[i] {
            Some(e) => {
                e.placement = *p;
                e.image.copy_from_slice(seen);
            }
            slot @ None => {
                *slot = Some(Box::new(Entry {
                    placement: *p,
                    image: *seen,
                }))
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{encode_into, FrameKey, MemberIdentity, LABEL_AREA_BYTES, VIRGIN};
    use tidefs_canonical_frame::{DatasetId, Kind, ObjectId, HEADER_BYTES};

    fn image(ordinal: u64) -> (FramePlacement, [u8; FRAME_BYTES]) {
        let mut bytes = [0; FRAME_BYTES];
        let frame = encode_into(
            FrameKey {
                object: ObjectId([3; 16]),
                dataset: DatasetId([4; 16]),
                kind: Kind::Data,
                ordinal,
                version: 1,
            },
            b"original",
            &mut bytes,
        )
        .unwrap();
        (
            FramePlacement {
                identity: MemberIdentity {
                    pool: [7; 16],
                    member: [8; 16],
                },
                offset: LABEL_AREA_BYTES,
                allocation_generation: VIRGIN,
                frame,
            },
            bytes,
        )
    }

    #[test]
    fn complete_image_and_binding_preserve_verifier_diagnostics() {
        let hints = Witnesses::default();
        let (p, bytes) = image(0);
        assert_eq!(hints.check(&p, &bytes), Ok(()));
        for (off, error) in [
            (0, FrameError::HeaderMismatch),
            (HEADER_BYTES, FrameError::DigestMismatch),
            (FRAME_BYTES - 1, FrameError::NonzeroPadding),
        ] {
            let mut damaged = bytes;
            damaged[off] ^= 1;
            assert_eq!(hints.check(&p, &damaged), Err(error));
            // Returning to the original bytes is safe: a rejection did not replace them.
            assert_eq!(hints.check(&p, &bytes), Ok(()));
        }
        let mut wrong = p;
        wrong.frame.digest[0] ^= 1;
        assert_eq!(hints.check(&wrong, &bytes), Err(FrameError::DigestMismatch));
    }

    #[test]
    fn remembered_image_cannot_mask_a_short_media_read_or_wrong_member() {
        use crate::{Error, FreshMember, BLOCK};
        use std::{fs::OpenOptions, io::ErrorKind};
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let (example, _) = image(0);
        let mut writer =
            FreshMember::create_new(&path, example.identity, 2 * LABEL_AREA_BYTES + 2 * BLOCK)
                .unwrap();
        let p = writer
            .persist_frame(example.frame.key, b"original")
            .unwrap();
        writer.member.data_witnesses = Some(Witnesses::default());
        let reader = writer.reader();
        reader.verify_frame(&p).unwrap();
        assert!(reader.data_witnesses.as_ref().unwrap().0.lock().unwrap()[0].is_some());
        let mut wrong = p;
        wrong.identity.member[0] ^= 1;
        assert!(matches!(
            reader.verify_frame(&wrong),
            Err(Error::WrongMember)
        ));
        // Force a real short pread, not a corrupted frame or an injected error.
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(p.offset + BLOCK - 1)
            .unwrap();
        assert!(
            matches!(reader.verify_frame(&p), Err(Error::Io(e)) if e.kind() == ErrorKind::UnexpectedEof)
        );
    }

    #[test]
    fn colliding_reallocated_and_busy_slots_do_not_authorize_another_frame() {
        let hints = Witnesses::default();
        let (p, bytes) = image(1);
        let (mut q, other) = image(1 + SLOTS as u64);
        q.allocation_generation = std::num::NonZeroU64::new(2).unwrap();
        assert_eq!(hints.check(&p, &bytes), Ok(()));
        assert_eq!(hints.check(&q, &other), Ok(()));
        let mut stale = p;
        stale.frame.digest = q.frame.digest;
        assert_eq!(hints.check(&stale, &bytes), Err(FrameError::DigestMismatch));
        let guard = hints.0.lock().unwrap();
        assert_eq!(hints.check(&stale, &bytes), Err(FrameError::DigestMismatch));
        assert_eq!(hints.check(&p, &bytes), Ok(()));
        drop(guard);
        assert_eq!(hints.check(&p, &bytes), Ok(()));
    }
}
