// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    file_attr, file_handles::Handles, lookup::Ledger, Error, FileNamespace, Grant, Persona,
};

pub(super) fn apply(
    view: &mut impl FileNamespace,
    handles: &mut Handles,
    credits: &mut Ledger,
    persona: Persona,
    request_owner: (u32, u32),
    parent: u64,
    arg: &[u8],
) -> Result<[u8; 144], i32> {
    if let Some(errno) = include!("create-gate.inc") {
        return Err(errno);
    }
    let (fixed, tail) = arg.split_at_checked(16).ok_or(22)?;
    let word = |i: usize| u32::from_le_bytes(fixed[i..i + 4].try_into().unwrap());
    let flags = word(0);
    let mode = word(4);
    let mask = word(8);
    let access = flags & 3;
    // Linux O_CREAT|O_EXCL. No append, truncate, special files, alternate
    // permission sets. Synchronous status flags are safe only for a write grant.
    let sync_write = matches!(access, 1 | 2) && persona.grant.permits(Grant::WRITE);
    let status = handles.abi.normalize(flags & !(3 | 64 | 128), sync_write);
    const EXCLUSIVE_CREATE: u32 = 64 | 128;
    if flags & EXCLUSIVE_CREATE != EXCLUSIVE_CREATE || status != 0 || access == 3 || word(12) != 0 {
        return Err(95);
    }
    let writable = persona.grant.writable_open();
    if access != 0 && !writable {
        return Err(30);
    }
    let canonical = if writable { 0o100600 } else { 0o100400 };
    if mask & !0o777 != 0 || mode & !mask != canonical {
        return Err(95);
    }
    let name = tail.strip_suffix(&[0]).ok_or(22)?;
    let (fh, entry) = handles.create_open(access, |held| {
        credits.with_new_lookup(|ledger| {
            let id = view
                .create(name, |n| include!("pin_external.inc"))
                .map_err(|e| match e {
                    Error::InvalidName => 22,
                    Error::NameExists => 17,
                    Error::NoSpace | Error::ProfileLimit => 28,
                    _ => 5,
                })?;
            let file = view.lookup_entry(name).map_err(|_| 5)?;
            if file.inode != id || file.size != 0 || file.links != 1 {
                return Err(5);
            }
            Ok((
                id,
                file_attr::entry(id.get(), file.size, file.links, persona),
            ))
        })
    })?;
    // fuse_entry_out followed by fuse_open_out (FOPEN_DIRECT_IO).
    let mut body = [0; 144];
    body[..128].copy_from_slice(&entry);
    body[128..136].copy_from_slice(&fh.to_le_bytes());
    body[136] = 1;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_local_member::AttachedNamespace;
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    const OWNER: (u32, u32) = (1065, 1849);
    fn fixture() -> (tempfile::TempDir, AttachedNamespace, u64) {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([3; 16]);
        let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
        p.create_filesystem(fs).unwrap();
        p.create_file(fs, b"old", b"original").unwrap();
        let stamp = p.view().unwrap().stamp();
        drop(p);
        let mut v = AttachedNamespace::writable_exact(&path, id, fs, 0, stamp.digest).unwrap();
        let old = v.lookup(b"old").unwrap().get();
        (t, v, old)
    }
    fn arg(flags: u32, mode: u32, mask: u32, name: &[u8]) -> Vec<u8> {
        [
            flags.to_le_bytes().as_slice(),
            &mode.to_le_bytes(),
            &mask.to_le_bytes(),
            &0u32.to_le_bytes(),
            name,
        ]
        .concat()
    }
    #[test]
    fn budget_and_flag_errors_never_publish_the_name_or_consume_a_handle() {
        let (t, mut v, old) = fixture();
        let path = t.path().join("member");
        let before = std::fs::read(&path).unwrap();
        let mut h = Handles::default();
        let mut ledger = Ledger::new(1);
        let rw = Persona {
            owner: OWNER,
            grant: Grant::CREATE.union(Grant::WRITE),
        };
        let good = arg(194, 0o100600, 0o22, b"fresh\0");
        for (persona, who, parent, errno) in [
            (rw, (0, 0), 1, 13),
            (
                Persona {
                    grant: Grant::WRITE,
                    ..rw
                },
                OWNER,
                1,
                1,
            ),
            (
                Persona {
                    grant: Grant::CREATE,
                    ..rw
                },
                OWNER,
                1,
                30,
            ),
            (rw, OWNER, old, 20),
        ] {
            assert_eq!(
                apply(&mut v, &mut h, &mut ledger, persona, who, parent, &good),
                Err(errno)
            );
        }
        for bad in [
            arg(66, 0o100600, 0, b"fresh\0"),
            arg(130, 0o100600, 0, b"fresh\0"),
            arg(194 | 512, 0o100600, 0, b"fresh\0"),
            arg(194 | 1024, 0o100600, 0, b"fresh\0"),
            arg(194, 0o40700, 0, b"fresh\0"),
            arg(194, 0o100644, 0, b"fresh\0"),
            arg(194, 0o100600, 0o4000, b"fresh\0"),
        ] {
            assert_eq!(
                apply(&mut v, &mut h, &mut ledger, rw, OWNER, 1, &bad),
                Err(95)
            );
        }
        for name in [b"old\0".as_slice(), b"fresh", b".\0", b"a/b\0", b"a\0b\0"] {
            let err = if name == b"old\0" { 17 } else { 22 };
            assert_eq!(
                apply(
                    &mut v,
                    &mut h,
                    &mut ledger,
                    rw,
                    OWNER,
                    1,
                    &arg(194, 0o100600, 0, name)
                ),
                Err(err)
            );
        }
        ledger.grant(old).unwrap();
        assert_eq!(
            apply(&mut v, &mut h, &mut ledger, rw, OWNER, 1, &good),
            Err(12)
        );
        ledger.forget(old, 1).unwrap();
        let mut full = Handles::default();
        for _ in 0..128 {
            full.open(rw, OWNER, old, 0, 0, 1).unwrap();
        }
        assert_eq!(
            apply(&mut v, &mut full, &mut ledger, rw, OWNER, 1, &good),
            Err(24)
        );
        assert!(std::fs::read(&path).unwrap() == before);
        assert!(matches!(v.lookup(b"fresh"), Err(Error::NameNotFound)));
        let out = apply(&mut v, &mut h, &mut ledger, rw, OWNER, 1, &good).unwrap();
        let id = v.lookup(b"fresh").unwrap();
        assert_ne!(id.get(), old);
        assert_eq!(&out[..8], &id.get().to_le_bytes());
        assert_eq!(&out[128..136], &1u64.to_le_bytes());
        assert_eq!(&out[136..], &1u64.to_le_bytes());
        assert_eq!(h.mode(id.get(), 1), Some(2));
        assert_eq!(ledger.count(id.get()), 1);
        ledger.forget(id.get(), 1).unwrap();
        assert!(h.references(id.get()));
        h.release(id.get(), 1).unwrap();
        assert!(!h.references(id.get()));
    }
    #[test]
    fn create_alone_returns_read_only_handle_and_maximum_byte_name() {
        let (_t, mut v, _) = fixture();
        let mut h = Handles::default();
        let mut ledger = Ledger::new(2);
        let p = Persona {
            owner: OWNER,
            grant: Grant::CREATE,
        };
        let mut name = vec![0xff; 255];
        name.push(0);
        let raw = arg(192, 0o100400, 0o22, &name);
        let out = apply(&mut v, &mut h, &mut ledger, p, OWNER, 1, &raw).unwrap();
        let n = v.lookup(&name[..255]).unwrap().get();
        assert_eq!(h.mode(n, 1), Some(0));
        assert_eq!(&out[100..104], &0o100400u32.to_le_bytes());
        assert_eq!(ledger.count(n), 1);
        assert_eq!(
            apply(&mut v, &mut h, &mut ledger, p, OWNER, 1, &raw),
            Err(17)
        );
        assert_eq!(ledger.count(n), 1);
    }
}
