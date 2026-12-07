// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::{fs, path::Path, sync::atomic::Ordering};
use tidefs_guest_ring::{with_mapping, Binding, Layout};
use tidefs_guest_volume::ReadOnlyExport;
use tidefs_local_member::{
    AttachedVolume, DatasetId, Error, LocalPool, MemberIdentity, RootExpectation, LABEL_AREA_BYTES,
};
use vm_memory::{Bytes, FileOffset, MmapRegion, VolatileMemory};

const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const VOL: DatasetId = DatasetId([4; 16]);
const GPA: u64 = 0x1_8000_0000;
const AV: usize = 256;
const US: usize = 512;
const HDR: usize = 768;
const ST: usize = 1024;
const DATA: usize = 4096;
fn paired() -> (MmapRegion<()>, MmapRegion<()>) {
    let size = DATA + 131072;
    let file = tempfile::tempfile().unwrap();
    file.set_len(size as u64).unwrap();
    let m = || MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), 0), size).unwrap();
    (m(), m())
}
fn layout() -> Layout {
    Layout {
        slots: 4,
        desc: 0,
        avail: AV,
        used: US,
    }
}
fn desc(m: &MmapRegion<()>, i: usize, at: usize, len: usize, flags: u16, next: u16) {
    let mut raw = [0; 16];
    raw[..8].copy_from_slice(&(GPA + at as u64).to_le_bytes());
    raw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
    raw[12..14].copy_from_slice(&flags.to_le_bytes());
    raw[14..].copy_from_slice(&next.to_le_bytes());
    m.as_volatile_slice().write_slice(&raw, 16 * i).unwrap();
}
struct Front<'a> {
    guest: &'a MmapRegion<()>,
    cursor: u16,
}
impl Front<'_> {
    /// A frontend with one outstanding head and a sentinel-filled guest buffer.
    fn request(
        &mut self,
        backend: &ReadOnlyExport,
        ring: &mut Binding<'_>,
        kind: u32,
        sector: u64,
        len: usize,
        output: bool,
    ) -> (u8, u32, Vec<u8>) {
        self.request_via(ring, kind, sector, len, output, |ring| {
            backend.serve_one(ring)
        })
    }
    fn request_via(
        &mut self,
        ring: &mut Binding<'_>,
        kind: u32,
        sector: u64,
        len: usize,
        output: bool,
        serve: impl FnOnce(&mut Binding<'_>) -> std::io::Result<bool>,
    ) -> (u8, u32, Vec<u8>) {
        self.request_bytes(ring, kind, sector, vec![0xb7; len], output, serve)
    }
    fn request_bytes(
        &mut self,
        ring: &mut Binding<'_>,
        kind: u32,
        sector: u64,
        mut b: Vec<u8>,
        output: bool,
        serve: impl FnOnce(&mut Binding<'_>) -> std::io::Result<bool>,
    ) -> (u8, u32, Vec<u8>) {
        let len = b.len();
        let m = self.guest;
        let v = m.as_volatile_slice();
        let mut header = [0; 16];
        header[..4].copy_from_slice(&kind.to_le_bytes());
        header[8..].copy_from_slice(&sector.to_le_bytes());
        v.write_slice(&header, HDR).unwrap();
        v.write_slice(&[0xff], ST).unwrap();
        v.write_slice(&b, DATA).unwrap();
        desc(m, 0, HDR, 16, 1, if len == 0 { 2 } else { 1 });
        if len != 0 {
            desc(m, 1, DATA, len, if output { 3 } else { 1 }, 2);
        }
        desc(m, 2, ST, 1, 2, u16::MAX);
        let slot = usize::from(self.cursor % 4);
        v.write_slice(&0u16.to_le_bytes(), AV + 4 + 2 * slot)
            .unwrap();
        self.cursor = self.cursor.wrapping_add(1);
        v.store(self.cursor.to_le(), AV + 2, Ordering::Release)
            .unwrap();
        assert!(serve(ring).unwrap());
        assert_eq!(
            u16::from_le(v.load(US + 2, Ordering::Acquire).unwrap()),
            self.cursor
        );
        let mut elem = [0; 8];
        v.read_slice(&mut elem, US + 4 + 8 * slot).unwrap();
        assert_eq!(&elem[..4], &[0; 4]);
        let mut status = [0];
        v.read_slice(&mut status, ST).unwrap();
        v.read_slice(&mut b, DATA).unwrap();
        (
            status[0],
            u32::from_le_bytes(elem[4..].try_into().unwrap()),
            b,
        )
    }
}
fn captured(path: &Path) -> Vec<u8> {
    let compressed =
        include_bytes!("../../tidefs-local-member/tests/fixtures/ublk-torn-takeover.img.zst");
    let bytes = zstd::bulk::decompress(compressed, 2359296).unwrap();
    assert_eq!(bytes.len(), 2359296);
    fs::write(path, &bytes).unwrap();
    bytes
}
#[test]
fn recovered_ublk_cut_serves_the_ring_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let before = captured(&path);
    assert!(matches!(
        ReadOnlyExport::open(&path, ID, VOL, 6, true),
        Err(Error::RootBelowFloor)
    ));
    assert!(matches!(
        ReadOnlyExport::open(&path, ID, DatasetId([9; 16]), 5, true),
        Err(Error::VolumeNotFound)
    ));
    let backend = ReadOnlyExport::open(&path, ID, VOL, 5, true).unwrap();
    assert_eq!(backend.stamp().generation.get(), 5);
    assert_eq!(backend.capacity(), 131072);
    assert_eq!(
        blake3::Hash::from_bytes(backend.stamp().digest)
            .to_hex()
            .as_str(),
        "70af72b196c2388706739c585afc2a2753da4421a1aee88bd73f764371d46ff0"
    );
    assert!(AttachedVolume::open(&path, ID, VOL, 5).is_err());
    let (b, g) = paired();
    let mut front = Front {
        guest: &g,
        cursor: 0,
    };
    with_mapping(b, layout(), GPA, 0, |mut ring| {
        let mut expected = vec![0; 131072];
        for (i, b) in expected[12288..20480].iter_mut().enumerate() {
            *b = (i % 239) as u8;
        }
        assert_eq!(
            front.request(&backend, &mut ring, 0, 0, 131072, true),
            (0, 131073, expected)
        );
        assert_eq!(
            front.request(&backend, &mut ring, 8, 0, 20, true),
            (0, 21, backend.serial().to_vec())
        );
        assert_eq!(
            front.request(&backend, &mut ring, 4, 0, 0, false),
            (0, 1, vec![])
        );
        for (kind, sector, len, out, status) in [
            (1, 24, 8192, false, 1),
            (11, 0, 16, false, 2),
            (13, 0, 16, false, 2),
            (99, 0, 512, true, 2),
            (0, 256, 512, true, 1),
            (0, 1 << 55, 512, true, 1),
            (0, u64::MAX, 512, true, 1),
            (0, 0, 511, true, 1),
            (0, 0, 512, false, 1),
            (8, 1, 20, true, 1),
            (8, 0, 19, true, 1),
            (4, 1, 0, false, 1),
        ] {
            assert_eq!(
                front.request(&backend, &mut ring, kind, sector, len, out),
                (status, 1, vec![0xb7; len])
            );
        }
        assert_eq!(
            front.request(&backend, &mut ring, 0, 24, 8192, true),
            (0, 8193, (0..8192).map(|i| (i % 239) as u8).collect())
        );
        assert_eq!(ring.stop().unwrap(), front.cursor);
    })
    .unwrap();
    drop(backend);
    let disabled = ReadOnlyExport::open(&path, ID, VOL, 5, false).unwrap();
    let (b, g) = paired();
    with_mapping(b, layout(), GPA, 0, |mut ring| {
        assert_eq!(
            Front {
                guest: &g,
                cursor: 0
            }
            .request(&disabled, &mut ring, 4, 0, 0, false),
            (2, 1, vec![])
        );
        assert_eq!(ring.stop().unwrap(), 1);
    })
    .unwrap();
    drop(disabled);
    assert_eq!(fs::read(path).unwrap(), before);
}

/// The producer is canonical_block::acknowledged_block_write_survives_server_loss_and_torn_takeover.
/// Its capture is after a kernel flush, backend loss and interrupted takeover. Never mutate it.
#[test]
#[ignore = "requires a fresh member capture from a disposable Linux ublk run"]
fn fresh_ublk_cut_serves_the_guest_ring() {
    use tidefs_local_member::{MemberReader, RootCopy};
    let path = std::path::PathBuf::from(
        std::env::var_os("TIDEFS_TEST_CUT_IMAGE").expect("path to freshly captured ublk member"),
    );
    let before = fs::read(&path).unwrap();
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(4).unwrap();
    let stamp = view.stamp();
    let g = stamp.generation.get();
    let cut = view.root_pairs()[((g - 1) % 2) as usize];
    assert_eq!(
        cut.primary,
        RootCopy::Valid(std::num::NonZeroU64::new(g - 1).unwrap())
    );
    assert_eq!(cut.backup, RootCopy::Damaged);
    drop(view);
    drop(reader);
    let export = ReadOnlyExport::open(
        &path,
        ID,
        VOL,
        RootExpectation {
            minimum_generation: g,
            expected_digest: Some(stamp.digest),
        },
        false,
    )
    .unwrap();
    assert_eq!(export.stamp(), stamp);
    assert_eq!(export.capacity(), 131072);
    let mut want = vec![0; 131072];
    for (i, b) in want[12288..20480].iter_mut().enumerate() {
        *b = (i % 239) as u8;
    }
    let (b, m) = paired();
    let mut f = Front {
        guest: &m,
        cursor: 0,
    };
    with_mapping(b, layout(), GPA, 0, |mut ring| {
        assert_eq!(
            f.request(&export, &mut ring, 0, 0, want.len(), true),
            (0, 131073, want)
        );
        assert_eq!(
            f.request(&export, &mut ring, 0, 255, 512, true),
            (0, 513, vec![0; 512])
        );
        assert_eq!(
            f.request(&export, &mut ring, 0, 256, 512, true),
            (1, 1, vec![0xb7; 512])
        );
        assert_eq!(ring.stop().unwrap(), 3);
    })
    .unwrap();
    drop(export);
    assert!(
        fs::read(&path).unwrap() == before,
        "guest reader changed the source image"
    );
}

#[test]
fn selection_controls_bytes_and_guest_id_not_the_member_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let other = DatasetId([3; 16]);
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    pool.create_volume(VOL, 8192).unwrap();
    pool.create_volume(other, 16384).unwrap();
    let previous = pool.write_volume(VOL, 4096, &[0x71; 512]).unwrap();
    let current = pool.write_volume(other, 4096, &[0x92; 512]).unwrap();
    drop(pool);
    let image = fs::read(&path).unwrap();
    // Both roots satisfy this floor. A retained predecessor must not supply a
    // guest-visible stamp or select an older version of the second volume.
    let expect = |digest| RootExpectation {
        minimum_generation: previous.generation.get(),
        expected_digest: Some(digest),
    };
    assert!(matches!(
        ReadOnlyExport::open(&path, ID, other, expect(previous.digest), false),
        Err(Error::RootDigestMismatch)
    ));
    let a = ReadOnlyExport::open(&path, ID, VOL, expect(current.digest), false).unwrap();
    let b = ReadOnlyExport::open(&path, ID, other, expect(current.digest), false).unwrap();
    assert_eq!((a.stamp(), b.stamp()), (current, current));
    let serial = a.serial();
    assert_ne!(serial, b.serial());
    assert_eq!((a.capacity(), b.capacity()), (8192, 16384));
    for (service, value) in [(&a, 0x71), (&b, 0x92)] {
        let (back, guest) = paired();
        let mut f = Front {
            guest: &guest,
            cursor: 0,
        };
        with_mapping(back, layout(), GPA, 0, |mut ring| {
            assert_eq!(
                f.request(service, &mut ring, 8, 0, 20, true),
                (0, 21, service.serial().to_vec())
            );
            assert_eq!(
                f.request(service, &mut ring, 0, 8, 512, true),
                (0, 513, vec![value; 512])
            );
            assert_eq!(ring.stop().unwrap(), 2);
        })
        .unwrap();
    }
    drop(a);
    drop(b);
    assert!(
        fs::read(&path).unwrap() == image,
        "guest export changed member bytes"
    );
    let renamed = dir.path().join("moved-member");
    fs::rename(path, &renamed).unwrap();
    assert_eq!(
        ReadOnlyExport::open(&renamed, ID, VOL, 0, false)
            .unwrap()
            .serial(),
        serial
    );
}

#[test]
fn a_late_frame_integrity_error_returns_no_partial_guest_data() {
    use std::os::unix::fs::FileExt;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    pool.create_volume(VOL, 16384).unwrap();
    let mut data = vec![0x71; 8192];
    let marker = *b"fault-on-private-test-frame-only";
    data[7000..7000 + marker.len()].copy_from_slice(&marker);
    pool.write_volume(VOL, 0, &data).unwrap();
    drop(pool);
    let export = ReadOnlyExport::open(&path, ID, VOL, 0, true).unwrap();
    let image = fs::read(&path).unwrap();
    let marks: Vec<_> = image
        .windows(marker.len())
        .enumerate()
        .filter(|(_, w)| *w == marker)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(marks.len(), 1);
    // Media fault injection on this disposable image only, after verified open.
    let inject = fs::OpenOptions::new().write(true).open(&path).unwrap();
    inject.write_all_at(&[0x09], marks[0] as u64).unwrap();
    inject.sync_all().unwrap();
    drop(inject);
    let (b, g) = paired();
    let mut f = Front {
        guest: &g,
        cursor: 0,
    };
    with_mapping(b, layout(), GPA, 0, |mut ring| {
        assert_eq!(
            f.request(&export, &mut ring, 0, 0, 512, true),
            (0, 513, data[..512].to_vec())
        );
        assert_eq!(
            f.request(&export, &mut ring, 0, 0, 8192, true),
            (1, 1, vec![0xb7; 8192])
        );
        assert_eq!(ring.stop().unwrap(), 2);
    })
    .unwrap();
}

#[test]
fn a_sparse_guest_read_requires_the_published_map_even_after_verified_open() {
    use std::os::unix::fs::FileExt;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 48 * 4096;
    let mut pool = LocalPool::create_new(&path, ID, size).unwrap();
    let map = size - LABEL_AREA_BYTES - pool.view().unwrap().remaining_append_bytes();
    let tip = pool.create_volume(VOL, 8192).unwrap();
    drop(pool);
    let export = ReadOnlyExport::open(&path, ID, VOL, tip.generation.get(), false).unwrap();
    let (b, g) = paired();
    let mut f = Front {
        guest: &g,
        cursor: 0,
    };
    with_mapping(b, layout(), GPA, 0, |mut ring| {
        assert_eq!(
            f.request(&export, &mut ring, 0, 1, 512, true),
            (0, 513, vec![0; 512])
        );
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut byte = [0];
        file.read_exact_at(&mut byte, map).unwrap();
        file.write_all_at(&[byte[0] ^ 0xff], map).unwrap();
        file.sync_all().unwrap();
        assert_eq!(
            f.request(&export, &mut ring, 0, 1, 512, true),
            (1, 1, vec![0xb7; 512])
        );
        file.write_all_at(&byte, map).unwrap();
        file.sync_all().unwrap();
        assert_eq!(
            f.request(&export, &mut ring, 0, 1, 512, true),
            (0, 513, vec![0; 512])
        );
        assert_eq!(ring.stop().unwrap(), 3);
    })
    .unwrap();
}

#[test]
fn zero_write_at_append_limit_preserves_the_neighbor_after_reopen() {
    use tidefs_guest_volume::StableExport;
    use tidefs_local_member::MemberReader;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 15 * 4096).unwrap();
    pool.create_volume(VOL, 8192).unwrap();
    let tip = pool.write_volume(VOL, 0, &[0x71; 4097]).unwrap();
    assert_eq!(pool.view().unwrap().remaining_append_bytes(), 4 * 4096);
    drop(pool);

    let mut writer = StableExport::open(&path, ID, VOL, tip.generation.get(), tip.digest).unwrap();
    let (b, g) = paired();
    let mut front = Front {
        guest: &g,
        cursor: 0,
    };
    with_mapping(b, layout(), GPA, 0, |mut ring| {
        // A nonzero OUT needs two data frames plus three metadata frames.
        let (status, used, _) =
            front.request_via(&mut ring, 1, 0, 4096, false, |r| writer.serve_one(r));
        assert_eq!((status, used), (1, 1));
        // Zeroing the same range removes the first chunk but keeps byte 4096
        // of the second. Exactly one data frame and three metadata frames fit.
        let (status, used, _) = front.request_bytes(&mut ring, 1, 0, vec![0; 4096], false, |r| {
            writer.serve_one(r)
        });
        assert_eq!((status, used), (0, 1));
    })
    .unwrap();
    drop(writer);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(tip.generation.get() + 2).unwrap(); // takeover + OUT
    assert_eq!(view.stamp().generation.get(), tip.generation.get() + 2);
    assert_eq!(view.remaining_append_bytes(), 0);
    let mut expected = vec![0; 8192];
    expected[4096] = 0x71;
    assert_eq!(view.read_volume(VOL, 0, 8192).unwrap(), expected);
}

#[test]
fn write_and_flush_never_acknowledge_a_damaged_retained_frame() {
    use std::os::unix::fs::FileExt;
    use tidefs_guest_volume::StableExport;
    for first in [1, 4] {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
        pool.create_volume(VOL, 16384).unwrap();
        let marker = *b"fault-on-private-test-frame-only";
        let mut data = vec![0x71; 4096];
        data[..marker.len()].copy_from_slice(&marker);
        let tip = pool.write_volume(VOL, 0, &data).unwrap();
        drop(pool);
        let mut writer =
            StableExport::open(&path, ID, VOL, tip.generation.get(), tip.digest).unwrap();
        let (b, g) = paired();
        let mut f = Front {
            guest: &g,
            cursor: 0,
        };
        with_mapping(b, layout(), GPA, 0, |mut ring| {
            macro_rules! req {
                ($k:expr,$at:expr,$n:expr,$w:expr) => {
                    f.request_via(&mut ring, $k, $at, $n, $w, |r| writer.serve_one(r))
                };
            }
            let attached = fs::read(&path).unwrap();
            // No FLUSH negotiated: OUT is still stable and malformed writes cannot append.
            assert_eq!(req!(4, 0, 0, false), (2, 1, vec![]));
            for (sector, len, output) in [
                (0, 511, false),
                (32, 512, false),
                (u64::MAX, 512, false),
                (0, 512, true),
            ] {
                assert_eq!(req!(1, sector, len, output), (1, 1, vec![0xb7; len]));
            }
            assert!(fs::read(&path).unwrap() == attached);
            assert_eq!(req!(1, 16, 512, false), (0, 1, vec![0xb7; 512]));
            writer.negotiate_flush(true);
            assert_eq!(req!(4, 0, 0, false), (0, 1, vec![]));
            let image = fs::read(&path).unwrap();
            let mut marks = image
                .windows(marker.len())
                .enumerate()
                .filter(|(_, w)| *w == marker);
            let pos = marks.next().unwrap().0 as u64;
            assert!(marks.next().is_none());
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.write_all_at(b"!", pos).unwrap();
            file.sync_all().unwrap();
            if first == 1 {
                assert_eq!(req!(1, 24, 512, false), (1, 1, vec![0xb7; 512]));
            } else {
                assert_eq!(req!(4, 0, 0, false), (1, 1, vec![]));
            }
            // Restoring media does not unfence the old writer or authorize a stale success.
            file.write_all_at(&marker[..1], pos).unwrap();
            file.sync_all().unwrap();
            assert_eq!(req!(4, 0, 0, false), (1, 1, vec![]));
            assert_eq!(req!(1, 24, 512, false), (1, 1, vec![0xb7; 512]));
            assert!(fs::read(&path).unwrap() == image);
            assert_eq!(ring.stop().unwrap(), f.cursor);
        })
        .unwrap();
        drop(writer);
        let reader =
            tidefs_local_member::ReadOnlyVolume::open(&path, ID, VOL, tip.generation.get() + 2)
                .unwrap();
        assert_eq!(reader.read(8192, 512).unwrap(), vec![0xb7; 512]);
        assert_eq!(reader.read(12288, 512).unwrap(), vec![0; 512]);
    }
}

#[test]
fn unrepresentable_guest_geometry_does_not_take_over() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    let tip = p.create_volume(VOL, 1u64 << 63).unwrap();
    drop(p);
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        tidefs_guest_volume::StableExport::open(&path, ID, VOL, tip.generation.get(), tip.digest),
        Err(Error::ProfileLimit)
    ));
    assert!(fs::read(&path).unwrap() == before);
}
