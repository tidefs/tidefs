// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{file_handles::Handles, Error, FileNamespace, Grant, Persona};
use std::num::NonZeroU64;

pub(super) fn apply(
    view: &mut impl FileNamespace,
    handles: &Handles,
    persona: Persona,
    request_owner: (u32, u32),
    node: u64,
    raw: &[u8; 40],
    data: &[u8],
) -> Result<u32, i32> {
    let wide = |i: usize| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
    let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
    let flags = handles.access_flags(word(32), persona.grant);
    let held = matches!(handles.mode(node,wide(0)),Some(mode @ (1|2)) if flags==mode);
    // LOCKOWNER carries an opaque owner token; no writeback page or locks are negotiated.
    let (size, write_flags, padding) = (word(16), word(20), word(36));
    if let Some(errno) = include!("write-file-gate.inc") {
        return Err(errno);
    }
    // A successful write confirms the durable root before copying a success reply
    // to the ring. O_DSYNC and O_SYNC use this same path, not a second commit.
    view.write(NonZeroU64::new(node).ok_or(9)?, wide(8), data)
        .map_err(|e| match e {
            Error::NoSpace => 28,
            Error::FileTooLarge => 27,
            Error::DetachedWrite => 116,
            _ => 5,
        })?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_local_member::AttachedNamespace;
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    #[test]
    fn writes_require_the_exact_open_mode_node_owner_and_size() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([3; 16]);
        let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
        p.create_filesystem(fs).unwrap();
        p.create_file(fs, b"file", b"initial").unwrap();
        let tip = p.view().unwrap().stamp();
        drop(p);
        let mut view = AttachedNamespace::writable_exact(&path, id, fs, 0, tip.digest).unwrap();
        let n = view.lookup(b"file").unwrap().get();
        let owner = (1000, 123);
        let persona = Persona {
            owner,
            grant: Grant::WRITE,
        };
        let mut h = Handles::default();
        let ro = h.open(persona, owner, n, 0, 0, 1).unwrap();
        let wo = h.open(persona, owner, n, 1, 0, 1).unwrap();
        let rw = h.open(persona, owner, n, 2, 0, 1).unwrap();
        let arg = |fh: u64, mode: u32, size: u32, off: u64| {
            let mut b = [0; 40];
            b[..8].copy_from_slice(&fh.to_le_bytes());
            b[8..16].copy_from_slice(&off.to_le_bytes());
            b[16..20].copy_from_slice(&size.to_le_bytes());
            b[32..36].copy_from_slice(&mode.to_le_bytes());
            b
        };
        let before = std::fs::read(&path).unwrap();
        for (fh, mode, size, off, errno) in [
            (ro, 0, 3, 1, 9),
            (ro, 2, 3, 1, 9),
            (wo, 2, 3, 1, 9),
            (rw, 1, 3, 1, 9),
            (rw, 2, 4, 1, 22),
            (rw, 2, 0, 1, 22),
            (rw, 2, 3, u64::MAX, 27),
        ] {
            assert_eq!(
                apply(
                    &mut view,
                    &h,
                    persona,
                    owner,
                    n,
                    &arg(fh, mode, size, off),
                    b"NEW"
                ),
                Err(errno)
            );
        }
        let good = arg(rw, 2, 3, 1);
        assert_eq!(
            apply(&mut view, &h, persona, (0, 0), n, &good, b"NEW"),
            Err(13)
        );
        assert_eq!(
            apply(&mut view, &h, persona, owner, n + 1, &good, b"NEW"),
            Err(9)
        );
        for grant in [Grant::READ_ONLY, Grant::RENAME, Grant::UNLINK] {
            assert_eq!(
                apply(
                    &mut view,
                    &h,
                    Persona { owner, grant },
                    owner,
                    n,
                    &good,
                    b"NEW"
                ),
                Err(30)
            );
        }
        for off in [20, 36] {
            let mut bad = good;
            bad[off] = 1;
            assert_eq!(
                apply(&mut view, &h, persona, owner, n, &bad, b"NEW"),
                Err(95)
            );
        }
        h.release(n, rw).unwrap();
        assert_eq!(
            apply(&mut view, &h, persona, owner, n, &good, b"NEW"),
            Err(9)
        );
        assert!(std::fs::read(&path).unwrap() == before);
        assert_eq!(
            apply(&mut view, &h, persona, owner, n, &arg(wo, 1, 3, 1), b"NEW"),
            Ok(3)
        );
        assert_eq!(
            view.read(NonZeroU64::new(n).unwrap(), 0, 9).unwrap(),
            b"iNEWial"
        );
    }
}
