// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::lookup_reply::Grant;
use tidefs_local_member::{AttachedNamespace, MemberReader};

#[test]
fn split_input_is_snapshotted_before_mutation_and_late_alias_fences() {
    let (t, node) = fixture();
    let path = t.path().join("member");
    let stamp = MemberReader::open(&path, ID)
        .unwrap()
        .recover_root(0)
        .unwrap()
        .stamp;
    let view = AttachedNamespace::writable_exact(&path, ID, FS, 0, stamp.digest).unwrap();
    let (b, g) = pair();
    let mem = FileQueueMemory::new(
        b,
        GPA,
        Layout {
            slots: 8,
            ..layout()
        },
        hiprio(),
        FileQueueBases::default(),
    )
    .unwrap();
    let mut f = Frontend {
        export: crate::FileExport::from_namespace(view, OWNER, Grant::WRITE, 1, mem),
        guest: g,
    };
    post_init(&f.guest, 0, 8, 7, 41);
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
    post_lookup(&f.guest, 1, b"\xff", OWNER.0, 1);
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 2);
    handle_tests::check(&mut f, node, OWNER, handle_tests::Op::Open(2, 0), Ok(1));
    // Use a noncontiguous readable payload in wire order, not address order.
    let mut before = None;
    for (base, alias) in [(3u16, false), (4, true)] {
        let v = f.guest.as_volatile_slice();
        let mut hdr = [0; 40];
        hdr[..4].copy_from_slice(&84u32.to_le_bytes());
        hdr[4] = 16;
        hdr[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
        hdr[16..24].copy_from_slice(&node.to_le_bytes());
        hdr[24..28].copy_from_slice(&OWNER.0.to_le_bytes());
        hdr[28..32].copy_from_slice(&OWNER.1.to_le_bytes());
        let mut arg = [0; 40];
        arg[0] = 1;
        arg[8] = 1;
        arg[16] = 4;
        arg[32] = 2;
        v.write_slice(&hdr, HDR).unwrap();
        v.write_slice(&arg, DAT).unwrap();
        v.write_slice(b"AB", 2600).unwrap();
        v.write_slice(b"cd", 2500).unwrap();
        v.write_slice(&[0x97; 16], OUT).unwrap();
        v.write_slice(&[0xd7; 8], ENTRY).unwrap();
        for (i, (at, n, flags)) in [
            (HDR, 40, 1),
            (DAT, 40, 1),
            (2600, 2, 1),
            (2500, 2, 1),
            (OUT, 16, 3),
            (if alias { 2601 } else { ENTRY }, 8, 2),
        ]
        .into_iter()
        .enumerate()
        {
            descriptor(
                &f.guest,
                i as u16,
                GPA + at as u64,
                n,
                flags,
                (i + 1) as u16,
            );
        }
        v.write_slice(&0u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 8))
            .unwrap();
        v.store((base + 1).to_le(), AV + 2, Ordering::Release)
            .unwrap();
        let ram = read::<4096>(&f.guest, 0);
        let result = f.export.service_turn().unwrap().requests;
        if alias {
            assert!(result.is_err());
            assert!(read::<4096>(&f.guest, 0) == ram);
            assert!(std::fs::read(&path).unwrap() == before.take().unwrap());
            assert!(f.export.service_turn().is_err());
        } else {
            assert_eq!(result.unwrap(), base + 1);
            assert_eq!(read::<8>(&f.guest, ENTRY), 4u64.to_le_bytes());
            assert_eq!(read::<8>(&f.guest, OUT), 24u64.to_le_bytes());
            before = Some(std::fs::read(&path).unwrap());
        }
    }
    drop(f);
    let mut recovered =
        AttachedNamespace::read_only(&path, ID, FS, stamp.generation.get() + 2).unwrap();
    let n = recovered.lookup(b"\xff").unwrap();
    assert_eq!(recovered.read(n, 0, 10).unwrap(), b"hABcd");
}
