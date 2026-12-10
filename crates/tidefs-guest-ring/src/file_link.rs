// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{file_attr, lookup::Ledger, Error, FileNamespace, Grant, Persona};
use std::num::NonZeroU64;

pub(super) fn apply(
    view: &mut impl FileNamespace,
    credits: &mut Ledger,
    persona: Persona,
    request_owner: (u32, u32),
    parent: u64,
    arg: &[u8],
) -> Result<[u8; 128], i32> {
    if request_owner != persona.owner {
        return Err(13);
    }
    if !view.is_writable() {
        return Err(30);
    }
    if !persona.grant.permits(Grant::LINK) {
        return Err(1);
    }
    if parent != 1 {
        return Err(20);
    }
    let (src, tail) = arg.split_at_checked(8).ok_or(22)?;
    let id = NonZeroU64::new(u64::from_le_bytes(src.try_into().unwrap())).ok_or(116)?;
    if id.get() == 1 {
        return Err(1);
    }
    let name = tail.strip_suffix(&[0]).ok_or(22)?;
    credits.with_extra_lookup(id.get(), || {
        view.link(id, name).map_err(|e| match e {
            Error::NameExists => 17,
            Error::InvalidName => 22,
            Error::NameNotFound => 116,
            Error::NoSpace => 28,
            _ => 5,
        })?;
        // Observe the result from the committed namespace, not from stale
        // source attributes. Never publish an invented link count.
        let file = view.lookup_entry(name).map_err(|_| 5)?;
        if file.inode != id {
            return Err(5);
        }
        Ok(file_attr::entry(id.get(), file.size, file.links, persona))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_local_member::AttachedNamespace;
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    #[test]
    fn link_errors_preserve_storage_and_lookup_credits() {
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
        p.create_file(fs, b"other", b"neighbor").unwrap();
        let tip = p.view().unwrap().stamp();
        drop(p);
        let owner = (1000, 123);
        let persona = Persona {
            owner,
            grant: Grant::LINK,
        };
        let mut l = Ledger::new(1);
        let arg = |id: u64, name: &[u8]| [id.to_le_bytes().as_slice(), name].concat();
        let mut v = AttachedNamespace::read_only(&path, id, fs, 0).unwrap();
        let n = v.lookup(b"file").unwrap().get();
        let mut name = vec![0xff; 255];
        name.push(0);
        let good = arg(n, &name);
        assert_eq!(apply(&mut v, &mut l, persona, owner, 1, &good), Err(30));
        drop(v);
        let mut v = AttachedNamespace::writable_exact(&path, id, fs, 0, tip.digest).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(apply(&mut v, &mut l, persona, owner, 1, &good), Err(116));
        l.grant(n).unwrap();
        for grant in [
            Grant::READ_ONLY,
            Grant::RENAME,
            Grant::UNLINK,
            Grant::WRITE,
            Grant::RESIZE,
        ] {
            assert_eq!(
                apply(&mut v, &mut l, Persona { owner, grant }, owner, 1, &good),
                Err(1)
            );
        }
        assert_eq!(apply(&mut v, &mut l, persona, (0, 0), 1, &good), Err(13));
        assert_eq!(apply(&mut v, &mut l, persona, owner, n, &good), Err(20));
        for (request, err) in [
            (vec![0; 7], 22),
            (arg(0, &name), 116),
            (arg(1, &name), 1),
            (arg(n, b"other\0"), 17),
            (arg(n, b"file\0"), 17),
            (arg(n, b"\0"), 22),
            (arg(n, b"missing terminator"), 22),
            (arg(n, b"a/b\0"), 22),
            (arg(n, b"..\0"), 22),
            (arg(n, b"a\0b\0"), 22),
        ] {
            assert_eq!(apply(&mut v, &mut l, persona, owner, 1, &request), Err(err));
        }
        assert_eq!(l.count(n), 1);
        assert!(std::fs::read(&path).unwrap() == before);
        let entry = apply(&mut v, &mut l, persona, owner, 1, &good).unwrap();
        assert_eq!(&entry[..8], &n.to_le_bytes());
        assert_eq!(&entry[104..108], &2u32.to_le_bytes());
        assert_eq!(l.count(n), 2);
        // Both LOOKUP and LINK replies are debited independently. Neither
        // FORGET removes the name; an old nodeid alone cannot link again.
        l.forget(n, 1).unwrap();
        assert_eq!(l.count(n), 1);
        l.forget(n, 1).unwrap();
        assert_eq!(
            apply(&mut v, &mut l, persona, owner, 1, &arg(n, b"again\0")),
            Err(116)
        );
        assert_eq!(v.lookup_entry(&name[..255]).unwrap().links, 2);
        v.unlink(&name[..255]).unwrap();
        v.unlink(b"file").unwrap();
        l.grant(n).unwrap();
        assert_eq!(apply(&mut v, &mut l, persona, owner, 1, &good), Err(116));
        assert_eq!(l.count(n), 1);
    }
}
