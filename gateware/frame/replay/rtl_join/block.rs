// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::sync::atomic::Ordering;
use tidefs_guest_ring::{with_mapping, Binding, Layout};
use tidefs_guest_volume::StableExport;
use vm_memory::{Bytes, FileOffset, MmapRegion, VolatileMemory};

const GPA: u64 = 0x1_8000_0000;
const AV: usize = 256;
const USED: usize = 512;
const HEADER: usize = 768;
const STATUS: usize = 1024;
const DATA: usize = 2048;
struct Front {
    ram: MmapRegion<()>,
    cursor: u16,
}
impl Front {
    // Post one head, then sample the actual used length and status byte from
    // the guest mapping. A failed IN must not disclose a prefix of the data.
    fn request(
        &mut self,
        backend: &mut StableExport,
        ring: &mut Binding<'_>,
        kind: u32,
        byte: u8,
    ) -> (u8, u32, Vec<u8>) {
        let v = self.ram.as_volatile_slice();
        let mut header = [0; 16];
        header[..4].copy_from_slice(&kind.to_le_bytes());
        // Sector seven straddles the 4032-byte canonical chunk boundary.
        if kind != 4 {
            header[8..].copy_from_slice(&7u64.to_le_bytes());
        }
        v.write_slice(&header, HEADER).unwrap();
        v.write_slice(&[0xff], STATUS).unwrap();
        let mut data = vec![byte; if kind == 4 { 0 } else { 1024 }];
        v.write_slice(&data, DATA).unwrap();
        let descriptor = |i: usize, at: usize, len: u32, flags: u16, next: u16| {
            let mut b = [0; 16];
            b[..8].copy_from_slice(&(GPA + at as u64).to_le_bytes());
            b[8..12].copy_from_slice(&len.to_le_bytes());
            b[12..14].copy_from_slice(&flags.to_le_bytes());
            b[14..].copy_from_slice(&next.to_le_bytes());
            v.write_slice(&b, i * 16).unwrap();
        };
        descriptor(0, HEADER, 16, 1, if data.is_empty() { 2 } else { 1 });
        if !data.is_empty() {
            descriptor(1, DATA, data.len() as u32, if kind == 0 { 3 } else { 1 }, 2);
        }
        descriptor(2, STATUS, 1, 2, u16::MAX);
        let slot = usize::from(self.cursor % 4);
        self.cursor += 1;
        v.write_slice(&0u16.to_le_bytes(), AV + 4 + 2 * slot)
            .unwrap();
        v.store(self.cursor.to_le(), AV + 2, Ordering::Release)
            .unwrap();
        assert!(backend.serve_one(ring).unwrap());
        assert_eq!(
            u16::from_le(v.load(USED + 2, Ordering::Acquire).unwrap()),
            self.cursor
        );
        let mut entry = [0; 8];
        v.read_slice(&mut entry, USED + 4 + 8 * slot).unwrap();
        assert_eq!(&entry[..4], &[0; 4]);
        let mut status = [0];
        v.read_slice(&mut status, STATUS).unwrap();
        v.read_slice(&mut data, DATA).unwrap();
        (
            status[0],
            u32::from_le_bytes(entry[4..].try_into().unwrap()),
            data,
        )
    }
}

pub(super) fn write_recovery(
    sim: &std::ffi::OsStr,
    id: MemberIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    for flush in [false, true] {
        replay(sim, id, flush)?;
    }
    Ok(())
}
fn replay(
    sim: &std::ffi::OsStr,
    id: MemberIdentity,
    flush: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let vol = DatasetId([50; 16]);
    let huge = DatasetId([51; 16]);
    let mut pool =
        LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64)?;
    pool.create_volume(huge, 1u64 << 63)?;
    let tip = pool.create_volume(vol, 8192)?;
    drop(pool);
    let before = std::fs::read(&path)?;
    let wrong = RootStamp {
        generation: NonZeroU64::MIN,
        ..tip
    };
    for (dataset, root) in [(vol, wrong), (huge, tip)] {
        let (port, probe) = PoolPort::new(sim, Failure::DamagedBeat, false)?;
        let refused = StableExport::open_with_file_port(&path, id, dataset, root, port);
        if dataset == vol {
            assert!(matches!(refused, Err(Error::RootStampMismatch)));
        } else {
            assert!(matches!(refused, Err(Error::ProfileLimit)));
        }
        assert!(probe.lock().unwrap().owner.is_none());
        assert!(std::fs::read(&path)? == before);
    }
    let (port, probe) = PoolPort::new(sim, Failure::DamagedBeat, false)?;
    let mut disk = StableExport::open_with_file_port(&path, id, vol, tip, port)?;
    assert_eq!(disk.sectors(), 16);
    disk.negotiate_flush(flush);
    let file = tempfile::tempfile()?;
    file.set_len(4096)?;
    let map = || MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), 0), 4096);
    let mut front = Front {
        ram: map()?,
        cursor: 0,
    };
    with_mapping(
        map()?,
        Layout {
            slots: 4,
            desc: 0,
            avail: AV,
            used: USED,
        },
        GPA,
        0,
        |mut ring| {
            // OUT is stable with or without the optional FLUSH feature.
            assert_eq!(
                front.request(&mut disk, &mut ring, 1, 0x71),
                (0, 1, vec![0x71; 1024])
            );
            assert_eq!(
                front.request(&mut disk, &mut ring, 0, 0xdd),
                (0, 1025, vec![0x71; 1024])
            );
            assert_eq!(
                front.request(&mut disk, &mut ring, 4, 0),
                (if flush { 0 } else { 2 }, 1, vec![])
            );
            {
                let mut f = probe.lock().unwrap();
                f.armed = true;
            }
            assert_eq!(
                front.request(&mut disk, &mut ring, 1, 0x37),
                (1, 1, vec![0x37; 1024])
            );
            assert!(probe.lock().unwrap().injected);
            let starts = probe.lock().unwrap().starts;
            assert_eq!(
                front.request(&mut disk, &mut ring, 1, 0x23),
                (1, 1, vec![0x23; 1024])
            );
            assert_eq!(
                front.request(&mut disk, &mut ring, 0, 0xdd),
                (1, 1, vec![0xdd; 1024])
            );
            assert_eq!(
                front.request(&mut disk, &mut ring, 4, 0),
                (if flush { 1 } else { 2 }, 1, vec![])
            );
            assert_eq!(probe.lock().unwrap().starts, starts);
            assert_eq!(ring.stop().unwrap(), front.cursor);
        },
    )?;
    drop(disk);
    let reader = MemberReader::open(&path, id)?;
    let view = reader.recover_pool(0)?;
    assert_eq!(
        view.stamp().generation,
        tip.generation.checked_add(2).unwrap()
    );
    let mut expected = vec![0; 8192];
    expected[7 * 512..9 * 512].fill(0x71);
    assert_eq!(view.read_volume(vol, 0, 8192)?, expected);
    assert_eq!(
        view.inspect_append_recovery()?.abandoned_prefix_bytes,
        5 * FRAME_BYTES as u64
    );
    println!("Guest block OUT/IN preserved both committed chunks after allocator failure (FLUSH negotiated: {flush})");
    Ok(())
}
