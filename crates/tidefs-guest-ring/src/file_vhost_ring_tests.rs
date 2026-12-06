// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
use std::{fs::File, os::unix::fs::FileExt};
use vm_memory::FileOffset;
const OFF: u64 = 65536;
const VA: u64 = 0x7f01_4000_0000;
const END: u64 = OFF + 4096;
pub(super) fn backing(len: u64, seals: SealFlags) -> File {
    let f: File = memfd_create(
        "tidefs-test-ram",
        MemfdFlags::ALLOW_SEALING | MemfdFlags::CLOEXEC,
    )
    .unwrap()
    .into();
    f.set_len(len).unwrap();
    fcntl_add_seals(&f, seals).unwrap();
    f
}
pub(super) fn state(i: u32, n: u32) -> [u8; 8] {
    let mut v = [0; 8];
    v[..4].copy_from_slice(&i.to_ne_bytes());
    v[4..].copy_from_slice(&n.to_ne_bytes());
    v
}
pub(super) fn addr(i: u32, l: Layout) -> [u8; 40] {
    let mut a = [0; 40];
    a[..4].copy_from_slice(&i.to_ne_bytes());
    for (at, index) in [(8, l.desc), (16, l.used), (24, l.avail)] {
        a[at..at + 8].copy_from_slice(&(VA + index as u64).to_ne_bytes());
    }
    // QEMU supplies this field even when the logging flag is clear.
    a[32..40].copy_from_slice(&(GPA + l.used as u64).to_ne_bytes());
    a
}
fn bind(file: File) -> Result<FileQueueMemory> {
    let mut m = [0; 40];
    m[..4].copy_from_slice(&1u32.to_ne_bytes());
    for (at, n) in [(8, GPA), (16, 4096), (24, VA), (32, OFF)] {
        m[at..at + 8].copy_from_slice(&n.to_ne_bytes());
    }
    let hp = FileVringMessages {
        num: &state(0, 4),
        addr: &addr(0, hiprio()),
        base: &state(0, 0),
    };
    let rq = FileVringMessages {
        num: &state(1, 4),
        addr: &addr(1, layout()),
        base: &state(1, 0),
    };
    let (file, m) = crate::file_control::tests::transfer_ram(file, m);
    FileQueueMemory::from_vhost_user_ram(
        file,
        FileRamWindow {
            guest_base: GPA,
            len: 4096,
            file_offset: OFF,
        },
        &m,
        [rq, hp],
    )
}
#[test]
fn translated_vrings_service_lookup_and_forget_only_in_the_authorized_window() {
    let (t, node) = fixture();
    let fd = backing(END + 65536, SealFlags::GROW | SealFlags::SHRINK);
    fd.write_all_at(&[0x76; 4096], OFF - 4096).unwrap();
    fd.write_all_at(&[0x98; 4096], END).unwrap();
    let guest = MmapRegion::from_file(FileOffset::new(fd.try_clone().unwrap(), OFF), 4096).unwrap();
    let memory = bind(fd.try_clone().unwrap()).unwrap();
    assert!(fd.set_len(OFF + 1).is_err());
    let export =
        ReadOnlyFileExport::open(&t.path().join("member"), ID, FS, 0, OWNER, 1, memory).unwrap();
    let mut f = Frontend { export, guest };
    post_init(&f.guest, 0, 4, 7, 41);
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
    lookup(&mut f, 1, b"\xff", OWNER.0, 1, 0, node);
    handle_tests::check(&mut f, node, OWNER, handle_tests::Op::Open(0, 0), Ok(1));
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    let base = index(&f.guest, US + 2).unwrap();
    assert_eq!(
        base, 3,
        "hiprio FORGET must not advance the ordinary cursor"
    );
    handle_read::post(&f.guest, base, handle_read::Query::new(node, 1, 1, 16));
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), base + 1);
    assert_eq!(&read::<4>(&f.guest, ENTRY), b"ello");
    assert_eq!(read::<4>(&f.guest, OUT), 20u32.to_le_bytes());
    handle_tests::check(&mut f, node, OWNER, handle_tests::Op::Release(1, 0), Ok(0));
    let mut buf = [0; 4096];
    fd.read_exact_at(&mut buf, OFF - 4096).unwrap();
    assert_eq!(buf, [0x76; 4096]);
    fd.read_exact_at(&mut buf, END).unwrap();
    assert_eq!(buf, [0x98; 4096]);
}
#[test]
fn unsealed_partial_or_unwritable_backing_cannot_activate() {
    for seals in [
        SealFlags::empty(),
        SealFlags::SHRINK,
        SealFlags::GROW,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK,
    ] {
        assert!(bind(backing(END, seals)).is_err());
    }
    assert!(bind(backing(END - 1, SealFlags::GROW | SealFlags::SHRINK)).is_err());
    let f = tempfile::tempfile().unwrap();
    f.set_len(END).unwrap();
    assert!(bind(f).is_err());
}
