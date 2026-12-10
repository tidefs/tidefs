// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{Error, FileNamespace, Grant, Persona};
use tidefs_local_member::RenameMode;

// Linux packs the fixed input and both terminated names into one argument.
pub(super) const MAX_ARG: usize = 16 + 2 * (255 + 1);

pub(super) fn apply(
    view: &mut impl FileNamespace,
    persona: Persona,
    request_owner: (u32, u32),
    node: u64,
    op: u32,
    arg: &[u8],
) -> i32 {
    if let Some(errno) = include!("rename-gate.inc") {
        return errno;
    }
    let result = (|| {
        let fixed = match op {
            12 => 8,
            45 => 16,
            _ => return Err(22),
        };
        let header = arg.get(..fixed).ok_or(22)?;
        let newdir = u64::from_le_bytes(header[..8].try_into().unwrap());
        if node != 1 || newdir != 1 {
            return Err(20);
        }
        let flags = if fixed == 16 {
            if header[12..] != [0; 4] {
                return Err(22);
            }
            u32::from_le_bytes(header[8..12].try_into().unwrap())
        } else {
            0
        };
        let mode = include!("rename-mode.inc");
        let pair = arg[fixed..].strip_suffix(&[0]).ok_or(22)?;
        let sep = pair.iter().position(|&b| b == 0).ok_or(22)?;
        let (from, to) = (&pair[..sep], &pair[sep + 1..]);
        // Both components (including embedded NUL or slash) are validated by
        // the canonical writer before begin_edit; no destination pre-unlink.
        view.rename(from, to, mode).map_err(|e| match e {
            Error::NameNotFound => 2,
            Error::NameExists => 17,
            Error::InvalidName => 22,
            Error::NoSpace => 28,
            Error::Io(e) if e.kind() == std::io::ErrorKind::Unsupported => 95,
            _ => 5,
        })
    })();
    result.err().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_local_member::AttachedNamespace;
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

    fn arg(dir: u64, flags: u32, padding: u32, names: &[u8]) -> Vec<u8> {
        [
            dir.to_le_bytes().as_slice(),
            &flags.to_le_bytes(),
            &padding.to_le_bytes(),
            names,
        ]
        .concat()
    }
    #[test]
    fn refuse_without_a_partial_edit_and_exchange_two_maximum_names() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([3; 16]);
        let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
        p.create_filesystem(fs).unwrap();
        let a = [0x88; 255];
        let b = [0x99; 255];
        p.create_file(fs, &a, b"first").unwrap();
        p.create_file(fs, &b, b"second").unwrap();
        let tip = p.view().unwrap().stamp();
        drop(p);
        let owner = (42, 11);
        let grant = Persona {
            owner,
            grant: Grant::RENAME,
        };
        let names = [&a[..], &[0], &b[..], &[0]].concat();
        let valid = arg(1, 2, 0, &names);
        assert_eq!(valid.len(), MAX_ARG);
        let mut ro = AttachedNamespace::read_only(&path, id, fs, 0).unwrap();
        assert_eq!(apply(&mut ro, grant, owner, 1, 45, &valid), 30);
        drop(ro);
        let mut view = AttachedNamespace::writable_exact(&path, id, fs, 0, tip.digest).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(apply(&mut view, grant, (42, 12), 1, 45, &valid), 13);
        assert_eq!(
            apply(
                &mut view,
                Persona {
                    owner,
                    grant: Grant::UNLINK
                },
                owner,
                1,
                45,
                &valid
            ),
            1
        );
        for (src, req, errno) in [
            (2, valid.clone(), 20),
            (1, arg(2, 2, 0, &names), 20),
            (1, arg(1, 1, 0, &names), 17),
            (1, arg(1, 3, 0, &names), 22),
            (1, arg(1, 2, 1, &names), 22),
            (1, arg(1, 0, 0, b"a\0b"), 22),
            (1, arg(1, 0, 0, b"a\0b\0c\0"), 22),
            (1, arg(1, 0, 0, b"a/\0b\0"), 22),
            (1, arg(1, 0, 0, b"a\0..\0"), 22),
            (1, arg(1, 0, 0, b"missing\0dest\0"), 2),
            (1, vec![0; 7], 22),
        ] {
            assert_eq!(apply(&mut view, grant, owner, src, 45, &req), errno);
        }
        assert!(std::fs::read(&path).unwrap() == before);
        let x = view.lookup(&a).unwrap();
        let y = view.lookup(&b).unwrap();
        assert_eq!(apply(&mut view, grant, owner, 1, 45, &valid), 0);
        assert_eq!((view.lookup(&a).unwrap(), view.lookup(&b).unwrap()), (y, x));
        let legacy = [1u64.to_le_bytes().as_slice(), &names].concat();
        assert_eq!(apply(&mut view, grant, owner, 1, 12, &legacy), 0);
        assert!(matches!(view.lookup(&a), Err(Error::NameNotFound)));
        assert_eq!(view.lookup(&b).unwrap(), y);
        assert_eq!(view.read(x, 0, 16).unwrap(), b"first");
    }
}
