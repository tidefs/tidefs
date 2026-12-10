// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{file_attr, file_handles::Handles, Error, FileNamespace, Grant, Persona};
use std::num::NonZeroU64;

pub(super) fn apply(
    view: &mut impl FileNamespace,
    handles: &Handles,
    persona: Persona,
    request_owner: (u32, u32),
    node: u64,
    raw: &[u8; 88],
) -> Result<[u8; 104], i32> {
    let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
    let wide = |i: usize| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
    // Require SIZE and FH. LOCKOWNER is opaque; it never grants access.
    let valid = word(0);
    let reserved_zero = [4, 72, 84].into_iter().all(|i| word(i) == 0);
    let held = matches!(handles.mode(node, wide(8)), Some(1 | 2));
    if let Some(errno) = include!("resize-file-gate.inc") {
        return Err(errno);
    }
    let id = NonZeroU64::new(node).ok_or(9)?;
    view.resize(id, wide(16)).map_err(|e| match e {
        Error::NoSpace => 28,
        Error::FileTooLarge => 27,
        Error::DetachedWrite => 116,
        _ => 5,
    })?;
    file_attr::observed_file(view, persona, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_local_member::AttachedNamespace;
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

    fn arg(fh: u64, size: u64, valid: u32) -> [u8; 88] {
        let mut raw = [0; 88];
        raw[..4].copy_from_slice(&valid.to_le_bytes());
        raw[8..16].copy_from_slice(&fh.to_le_bytes());
        raw[16..24].copy_from_slice(&size.to_le_bytes());
        raw
    }
    #[test]
    fn refuse_stale_handles_mixed_attributes_and_oversize_without_mutation() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([3; 16]);
        let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
        pool.create_filesystem(fs).unwrap();
        pool.create_file(fs, b"file", b"initial").unwrap();
        let tip = pool.view().unwrap().stamp();
        drop(pool);
        let owner = (1000, 123);
        let persona = Persona {
            owner,
            grant: Grant::RESIZE,
        };
        let mut h = Handles::default();
        let mut ro = AttachedNamespace::read_only(&path, id, fs, 0).unwrap();
        let n = ro.lookup(b"file").unwrap().get();
        assert_eq!(
            apply(&mut ro, &h, persona, owner, n, &arg(1, 0, 72)),
            Err(30)
        );
        drop(ro);
        let mut v = AttachedNamespace::writable_exact(&path, id, fs, 0, tip.digest).unwrap();
        let read = h.open(persona, owner, n, 0, 0, 1).unwrap();
        let write = h.open(persona, owner, n, 1, 0, 1).unwrap();
        let released = h.open(persona, owner, n, 2, 0, 1).unwrap();
        h.release(n, released).unwrap();
        let before = std::fs::read(&path).unwrap();
        let good = arg(write, 2, 72);
        for grant in [Grant::READ_ONLY, Grant::RENAME, Grant::UNLINK, Grant::WRITE] {
            assert_eq!(
                apply(&mut v, &h, Persona { owner, grant }, owner, n, &good),
                Err(1)
            );
        }
        assert_eq!(apply(&mut v, &h, persona, (0, 0), n, &good), Err(13));
        assert_eq!(apply(&mut v, &h, persona, owner, n + 1, &good), Err(9));
        for fh in [read, released, u64::MAX] {
            assert_eq!(
                apply(&mut v, &h, persona, owner, n, &arg(fh, 2, 72)),
                Err(9)
            );
        }
        for valid in [
            0,
            8,
            64,
            72 | 1,
            72 | 2,
            72 | 4,
            72 | 16,
            72 | 32,
            72 | 1024,
            72 | 2048,
            0xffff_ffff,
        ] {
            assert_eq!(
                apply(&mut v, &h, persona, owner, n, &arg(write, 2, valid)),
                Err(95)
            );
        }
        for offset in [4, 72, 84] {
            let mut bad = good;
            bad[offset] = 1;
            assert_eq!(apply(&mut v, &h, persona, owner, n, &bad), Err(22));
        }
        for size in [4033, u64::MAX] {
            assert_eq!(
                apply(&mut v, &h, persona, owner, n, &arg(write, size, 72)),
                Err(27)
            );
        }
        // Same size is a no-op on healthy media, but still verifies the old payload.
        let attr = apply(&mut v, &h, persona, owner, n, &arg(write, 7, 72)).unwrap();
        assert_eq!(&attr[24..32], &7u64.to_le_bytes());
        assert!(std::fs::read(&path).unwrap() == before);
        let mut shrink = arg(write, 0, 584);
        shrink[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(
            &apply(&mut v, &h, persona, owner, n, &shrink).unwrap()[24..32],
            &0u64.to_le_bytes()
        );
        let attr = apply(&mut v, &h, persona, owner, n, &arg(write, 4032, 72)).unwrap();
        assert_eq!(&attr[24..32], &4032u64.to_le_bytes());
        assert_eq!(&attr[16..24], &n.to_le_bytes());
        assert!(v.read(NonZeroU64::new(n).unwrap(), 0, 4096).unwrap() == vec![0; 4032]);
    }
}
