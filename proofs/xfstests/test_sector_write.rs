// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::cell::{Cell, RefCell};

mod tidefs_kmod_bridge {
    pub mod kernel_types {
        #[derive(Debug, PartialEq)]
        pub enum Errno {
            EFBIG,
            EINVAL,
            ENODEV,
            EIO,
            EOVERFLOW,
        }
        pub struct CommittedRootIoCtx {
            pub read_sectors_fn: Option<unsafe fn(u64, *mut u8, u32) -> i32>,
            pub write_sectors_fn: Option<unsafe fn(u64, *const u8, u32) -> i32>,
            pub data_area_offset: u64,
            pub sector_size: u32,
        }
    }
}
use tidefs_kmod_bridge::kernel_types::{CommittedRootIoCtx, Errno};
struct Engine;
impl Engine {
    const ENGINE_FILE_DATA_OFFSET: u64 = 0;
}
include!(env!("WRITER_RS"));

const SECTOR: usize = 512;
thread_local! {
    static DISK: RefCell<Vec<u8>> = RefCell::new(vec![0; 5 * SECTOR]);
    static READS: Cell<usize> = const { Cell::new(0) };
    static FAIL_READ: Cell<bool> = const { Cell::new(false) };
}
unsafe fn load(sector: u64, buf: *mut u8, len: u32) -> i32 {
    READS.set(READS.get() + 1);
    if FAIL_READ.get() {
        return -1;
    }
    let at = sector as usize * SECTOR;
    DISK.with_borrow(|d| unsafe {
        std::slice::from_raw_parts_mut(buf, len as usize)
            .copy_from_slice(&d[at..at + len as usize]);
    });
    0
}
unsafe fn store(sector: u64, buf: *const u8, len: u32) -> i32 {
    let at = sector as usize * SECTOR;
    DISK.with_borrow_mut(|d| unsafe {
        d[at..at + len as usize].copy_from_slice(std::slice::from_raw_parts(buf, len as usize));
    });
    0
}

#[test]
fn read_only_the_sectors_that_must_preserve_bytes() {
    let mut ctx = CommittedRootIoCtx {
        read_sectors_fn: Some(load),
        write_sectors_fn: Some(store),
        data_area_offset: SECTOR as u64,
        sector_size: SECTOR as u32,
    };
    let original: Vec<u8> = (0..5 * SECTOR).map(|p| 1 + (p % 251) as u8).collect();
    for (at, len, edges) in [(0, 512, 0), (512, 1024, 0), (128, 128, 1), (256, 1024, 2)] {
        for zero in [true, false] {
            let data = if zero { Vec::new() } else { vec![0xbe; len] };
            for (reader, fail) in [(true, false), (true, true), (false, false)] {
                ctx.read_sectors_fn = reader.then_some(load);
                FAIL_READ.set(fail);
                READS.set(0);
                DISK.with_borrow_mut(|d| d.copy_from_slice(&original));
                // Reused scratch must not leak its old contents into a full-sector zero.
                let mut scratch = [0x73; SECTOR];
                let got = Engine::write_live_entry_to_storage(
                    &ctx,
                    at as u64,
                    len as u64,
                    &data,
                    zero,
                    &mut scratch,
                );
                let mut expected = original.clone();
                if edges == 0 || (reader && !fail) {
                    assert_eq!(got, Ok(()));
                    assert_eq!(READS.get(), edges);
                    expected[SECTOR + at..SECTOR + at + len].fill(if zero { 0 } else { 0xbe });
                } else {
                    // Each partial test starts at an edge, before any full-sector write.
                    assert_eq!(got, Err(if reader { Errno::EIO } else { Errno::ENODEV }));
                    assert_eq!(READS.get(), usize::from(reader));
                }
                DISK.with_borrow(|d| assert_eq!(*d, expected));
            }
        }
    }
}
