// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};
use vm_memory::FileOffset;
const AV: usize = 256;
const US: usize = 512;
const DAT: usize = 1000;
const ST: usize = 1100;
fn layout() -> Layout {
    Layout {
        slots: 4,
        desc: 0,
        avail: AV,
        used: US,
    }
}
fn pair() -> (MmapRegion<()>, MmapRegion<()>) {
    let file = tempfile::tempfile().unwrap();
    file.set_len(4096).unwrap();
    let map =
        || MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), 0), 4096).unwrap();
    (map(), map())
}
fn read<const N: usize>(m: &MmapRegion<()>, off: usize) -> [u8; N] {
    let mut b = [0; N];
    m.as_volatile_slice().read_slice(&mut b, off).unwrap();
    b
}
const GPA: u64 = 0x1_4000_0000;
const HDR: usize = 1600;
fn descriptor(m: &MmapRegion<()>, i: u16, gpa: u64, len: u32, flags: u16, next: u16) {
    let mut raw = [0; 16];
    raw[..8].copy_from_slice(&gpa.to_le_bytes());
    raw[8..12].copy_from_slice(&len.to_le_bytes());
    raw[12..14].copy_from_slice(&flags.to_le_bytes());
    raw[14..].copy_from_slice(&next.to_le_bytes());
    m.as_volatile_slice()
        .write_slice(&raw, usize::from(i) * 16)
        .unwrap();
}
fn offer(m: &MmapRegion<()>, base: u16, head: u16) {
    let v = m.as_volatile_slice();
    let i = |n| (head + n) % 4;
    descriptor(m, head, GPA + HDR as u64, 16, 1, i(1));
    descriptor(m, i(1), GPA + DAT as u64, 4, 3, i(2));
    descriptor(m, i(2), GPA + DAT as u64 + 8, 2, 3, i(3));
    descriptor(m, i(3), GPA + ST as u64, 1, 2, 0xffff);
    v.write_slice(&head.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}
fn response() -> Reply {
    Reply::Ok(b"TideFS".to_vec())
}

#[test]
fn shared_mapping_wraps_and_stops_before_new_work() {
    let (backend, guest) = pair();
    guest
        .as_volatile_slice()
        .store(u16::MAX.to_le(), US + 2, Ordering::Release)
        .unwrap();
    offer(&guest, u16::MAX, 3);
    guest.as_volatile_slice().write_slice(&[0xff], ST).unwrap();
    with_mapping(backend, layout(), GPA, u16::MAX, |mut ring| {
        assert!(ring
            .serve_one(|req| {
                assert_eq!(req.output_len, 6);
                assert!(req.input.is_empty());
                Ok(response())
            })
            .unwrap());
        assert_eq!(index(&guest, US + 2).unwrap(), 0);
        assert_eq!(read::<8>(&guest, US + 4 + 3 * 8), [3, 0, 0, 0, 7, 0, 0, 0]);
        assert_eq!(read::<10>(&guest, DAT), *b"Tide\0\0\0\0FS");
        assert_eq!(read::<1>(&guest, ST), [0]);
        assert!(!ring.serve_one(|_| panic!("empty queue")).unwrap());
        offer(&guest, 0, 3);
        assert!(ring.serve_one(|_| Ok(response())).unwrap());
        assert_eq!(ring.stop().unwrap(), 1);
        assert!(ring.bound.is_none());
        offer(&guest, 1, 1);
        assert!(ring.serve_one(|_| panic!("stopped queue")).is_err());
        assert!(ring.stop().is_err());
        assert_eq!(index(&guest, US + 2).unwrap(), 1);
    })
    .unwrap()
}

// A real store succeeds, then the wrapper reports an error. This deliberately
// includes the hard case where a frontend can already see the released index.
struct Cut<'a, 'b> {
    real: &'a mut Stores<'b>,
    cut: u8,
}
impl Cut<'_, '_> {
    fn after(&self, stage: u8) -> Result<()> {
        if stage == self.cut {
            Err(io::Error::other("ambiguous store"))
        } else {
            Ok(())
        }
    }
}
impl Sink for Cut<'_, '_> {
    fn payload(&mut self) -> Result<()> {
        self.real.payload()?;
        self.after(1)
    }
    fn status(&mut self) -> Result<()> {
        self.real.status()?;
        self.after(2)
    }
    fn element(&mut self) -> Result<()> {
        self.real.element()?;
        self.after(3)
    }
    fn release(&mut self) -> Result<()> {
        self.real.release()?;
        self.after(4)
    }
}
#[test]
fn uncertain_store_at_each_cut_pins_and_fences() {
    for cut in 1..=4 {
        let (backend, guest) = pair();
        offer(&guest, 0, 2);
        guest.as_volatile_slice().write_slice(&[0xff], ST).unwrap();
        with_mapping(backend, layout(), GPA, 0, |mut ring| {
            assert!(ring
                .serve_using(|_| Ok(response()), |real| publish(&mut Cut { real, cut }))
                .is_err());
            assert_eq!(index(&guest, US + 2).unwrap(), u16::from(cut == 4));
            assert_eq!(
                read::<8>(&guest, US + 4),
                if cut >= 3 {
                    [2, 0, 0, 0, 7, 0, 0, 0]
                } else {
                    [0; 8]
                }
            );
            assert_eq!(read::<1>(&guest, ST), [if cut >= 2 { 0 } else { 0xff }]);
            assert_eq!(read::<4>(&guest, DAT), *b"Tide");
            assert!(ring
                .serve_one(|_| panic!("retried an uncertain store"))
                .is_err());
            assert!(ring.stop().is_err());
            assert!(ring.bound.is_some());
        })
        .unwrap();
    }
}
#[test]
fn preparation_unwind_never_reopens_binding() {
    let (backend, guest) = pair();
    offer(&guest, 0, 0);
    with_mapping(backend, layout(), GPA, 0, |mut ring| {
        assert!(catch_unwind(AssertUnwindSafe(
            || ring.serve_one(|_| panic!("decoder failed"))
        ))
        .is_err());
        assert!(ring.stop().is_err());
        assert!(ring.serve_one(|_| panic!("retried decoder")).is_err());
        assert_eq!(index(&guest, US + 2).unwrap(), 0);
    })
    .unwrap();
}
#[test]
fn invalid_late_span_never_writes_earlier_payload() {
    for off in [DAT + 1, US + 4, AV + 4 + 8, ST, HDR, 4096] {
        let (backend, guest) = pair();
        offer(&guest, 0, 1);
        with_mapping(backend, layout(), GPA, 0, |mut ring| {
            descriptor(&guest, 3, GPA + off as u64, 2, 3, 0);
            assert!(ring
                .serve_one(|_| panic!("service invoked before validating last data span"))
                .is_err());
            assert_eq!(read::<4>(&guest, DAT), [0; 4]);
            assert_eq!(index(&guest, US + 2).unwrap(), 0);
            assert!(ring.stop().is_err());
        })
        .unwrap();
    }
}

#[test]
fn partial_payload_copy_is_not_a_completion() {
    let (backend, guest) = pair();
    offer(&guest, 0, 0);
    guest.as_volatile_slice().write_slice(&[0xff], ST).unwrap();
    with_mapping(backend, layout(), GPA, 0, |mut ring| {
        let err = ring.serve_using(
            |_| Ok(response()),
            |stores| {
                let (at, bytes) = &stores.response.payload[0];
                stores
                    .mem
                    .as_volatile_slice()
                    .write_slice(&bytes[..2], *at)
                    .unwrap();
                Err(io::Error::other("short payload copy"))
            },
        );
        assert!(err.is_err());
        assert_eq!(read::<4>(&guest, DAT), *b"Ti\0\0");
        assert_eq!(read::<1>(&guest, ST), [0xff]);
        assert_eq!(index(&guest, US + 2).unwrap(), 0);
        assert!(ring.serve_one(|_| panic!("retried short copy")).is_err());
        assert!(ring.stop().is_err());
    })
    .unwrap();
}

#[test]
fn saved_write_destinations_survive_table_edits_during_service() {
    let (backend, guest) = pair();
    offer(&guest, 0, 0);
    let g = guest.as_volatile_slice();
    g.write_slice(&8u32.to_le_bytes(), HDR).unwrap();
    g.write_slice(&19u64.to_le_bytes(), HDR + 8).unwrap();
    g.write_slice(&[0xff], ST).unwrap();
    with_mapping(backend, layout(), GPA, 0, |mut ring| {
        assert!(ring
            .serve_one(|req| {
                assert_eq!((req.kind, req.sector, req.output_len), (8, 19, 6));
                descriptor(&guest, 1, GPA + 1400, 4, 3, 2);
                descriptor(&guest, 3, GPA + 1500, 1, 2, 0);
                Ok(response())
            })
            .unwrap());
        assert_eq!(read::<10>(&guest, DAT), *b"Tide\0\0\0\0FS");
        assert_eq!(read::<1>(&guest, ST), [0]);
        assert_eq!(read::<4>(&guest, 1400), [0; 4]);
        assert_eq!(ring.stop().unwrap(), 1);
    })
    .unwrap()
}
#[test]
fn input_is_owned_and_error_writes_only_status() {
    let (backend, guest) = pair();
    offer(&guest, 0, 0);
    let g = guest.as_volatile_slice();
    g.write_slice(b"data", DAT).unwrap();
    descriptor(&guest, 1, GPA + DAT as u64, 4, 1, 3);
    with_mapping(backend, layout(), GPA, 0, |mut ring| {
        assert!(ring
            .serve_one(|req| {
                g.write_slice(b"edit", DAT).unwrap();
                assert_eq!(req.input, b"data");
                assert_eq!(req.output_len, 0);
                Ok(Reply::IoError)
            })
            .unwrap());
        assert_eq!(read::<4>(&guest, DAT), *b"edit");
        assert_eq!(read::<1>(&guest, ST), [1]);
        assert_eq!(read::<8>(&guest, US + 4), [0, 0, 0, 0, 1, 0, 0, 0]);
        offer(&guest, 1, 0);
        assert!(ring.serve_one(|_| Ok(Reply::Unsupported)).unwrap());
        assert_eq!(read::<4>(&guest, DAT), *b"edit");
        assert_eq!(read::<1>(&guest, ST), [2]);
    })
    .unwrap()
}
#[test]
fn bad_success_length_writes_neither_status_nor_payload() {
    for len in [0, 5, 7] {
        let (backend, guest) = pair();
        offer(&guest, 0, 0);
        guest.as_volatile_slice().write_slice(&[0xff], ST).unwrap();
        with_mapping(backend, layout(), GPA, 0, |mut ring| {
            assert!(ring.serve_one(|_| Ok(Reply::Ok(vec![7; len]))).is_err());
            assert_eq!(index(&guest, US + 2).unwrap(), 0);
            assert_eq!(read::<1>(&guest, ST), [0xff]);
            assert_eq!(read::<4>(&guest, DAT), [0; 4]);
            assert!(ring.stop().is_err());
        })
        .unwrap();
    }
}
#[test]
fn bad_shape_never_reaches_service_or_any_guest_write() {
    for (i, gpa, len, flags, next) in [
        (0, GPA + HDR as u64, 15, 1, 1),
        (0, GPA + HDR as u64, 16, 3, 1),
        (1, GPA + DAT as u64, 4, 7, 2),
        (1, GPA + DAT as u64, 4, 3, 1),
        (2, GPA + DAT as u64 + 8, 2, 3, 4),
        (2, GPA + DAT as u64 + 8, 2, 1, 3),
        (3, GPA + ST as u64, 1, 0, 0),
        (3, GPA + ST as u64, 2, 2, 0),
        (2, GPA - 1, 2, 3, 3),
        (2, u64::MAX, 2, 3, 3),
    ] {
        let (backend, guest) = pair();
        offer(&guest, 0, 0);
        descriptor(&guest, i, gpa, len, flags, next);
        let snapshot = read::<4096>(&guest, 0);
        with_mapping(backend, layout(), GPA, 0, |mut ring| {
            assert!(ring
                .serve_one(|_| panic!("invalid chain reached service"))
                .is_err());
            assert!(ring.stop().is_err());
        })
        .unwrap();
        assert_eq!(read::<4096>(&guest, 0), snapshot);
    }
}

#[test]
fn every_graph_in_rocq_four_slot_family_matches_observed_guest_bytes() {
    let mut oracle = include_str!("descriptor-cases.txt").trim_end().bytes();
    let (backend, guest) = pair();
    // Use independent bindings after terminal rejections, not a bypass of fencing.
    drop(backend);
    for len in [1u32, 2] {
        for f1 in 0..4 {
            for j1 in 0..4 {
                for f2 in 0..4 {
                    for j2 in 0..4 {
                        let expected = oracle.next().unwrap();
                        let file = guest.file_offset().unwrap().file().try_clone().unwrap();
                        let backend =
                            MmapRegion::from_file(FileOffset::new(file, 0), 4096).unwrap();
                        guest
                            .as_volatile_slice()
                            .write_slice(&[0; 4096], 0)
                            .unwrap();
                        offer(&guest, 0, 0);
                        descriptor(&guest, 1, GPA + DAT as u64, len, f1, j1);
                        descriptor(&guest, 2, GPA + DAT as u64 + 8, 1, f2, j2);
                        descriptor(&guest, 3, 0, 0, 0, 0);
                        guest
                            .as_volatile_slice()
                            .write_slice(&[0x55; 10], DAT)
                            .unwrap();
                        with_mapping(backend, layout(), GPA, 0, |mut ring| {
                            let mut called = false;
                            let result = ring.serve_one(|req| {
                                called = true;
                                Ok(Reply::Ok(vec![0x77; req.output_len]))
                            });
                            assert_eq!(called, expected != b'X', "n={len} ({f1},{j1}) ({f2},{j2})");
                            assert_eq!(result.ok(), (expected != b'X').then_some(true));
                            let accepted = expected != b'X';
                            assert_eq!(index(&guest, US + 2).unwrap(), u16::from(accepted));
                            let mut bytes = [0x55; 10];
                            match expected {
                                b'A' => bytes[0] = 0,
                                b'B' => bytes[8] = 0,
                                b'C' => {
                                    bytes[..len as usize].fill(0x77);
                                    bytes[8] = 0
                                }
                                b'X' => (),
                                _ => panic!("unknown oracle verdict"),
                            };
                            assert_eq!(
                                read::<10>(&guest, DAT),
                                bytes,
                                "n={len} ({f1},{j1}) ({f2},{j2})"
                            );
                            let used_len = match expected {
                                b'A' | b'B' => 1,
                                b'C' => 1 + len,
                                b'X' => 0,
                                _ => unreachable!(),
                            };
                            assert_eq!(read::<4>(&guest, US + 8), used_len.to_le_bytes());
                        })
                        .unwrap();
                    }
                }
            }
        }
    }
    assert!(oracle.next().is_none());
}

#[path = "forget_tests.rs"]
mod hiprio;

#[cfg(feature = "canonical-lookup")]
#[path = "lookup_reply_tests.rs"]
mod lookup_reply;
