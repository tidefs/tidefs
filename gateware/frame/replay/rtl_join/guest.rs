// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::sync::atomic::Ordering;
use tidefs_guest_ring::{
    FileExport, FileGrants, FilePortExportConfig, FileQueueBases, FileQueueMemory, GuestOpenAbi,
    Layout,
};
use tidefs_local_member::AttachedNamespace;
use vm_memory::{Bytes, FileOffset, MmapRegion, VolatileMemory};

// A single producer/consumer pair sharing a regular file, not a Linux guest.
const GPA: u64 = 0x1_0000_0000;
const AV: usize = 256;
const USED: usize = 512;
const HEADER: usize = 1024;
const ARG: usize = 1152;
const INPUT: usize = 1280;
const OUT: usize = 2048;
const BODY: usize = 2176;
const OWNER: (u32, u32) = (1033, 2949);
const CANARY: u8 = 0x97;
struct Guest {
    ram: MmapRegion<()>,
    base: u16,
}
impl Guest {
    fn new() -> Result<(Self, FileQueueMemory), Box<dyn std::error::Error>> {
        let file = tempfile::tempfile()?;
        file.set_len(4096)?;
        let map = || MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), 0), 4096);
        let mem = FileQueueMemory::new(
            map()?,
            GPA,
            Layout {
                slots: 8,
                desc: 0,
                avail: AV,
                used: USED,
            },
            Layout {
                slots: 4,
                desc: 128,
                avail: 352,
                used: 624,
            },
            FileQueueBases::default(),
        )?;
        Ok((
            Self {
                ram: map()?,
                base: 0,
            },
            mem,
        ))
    }
    // Publish one direct chain, then read the consumer's used entry, FUSE reply
    // header and body through the other mapping. Never fabricate a success body.
    fn request(
        &mut self,
        export: &mut FileExport,
        op: u32,
        node: u64,
        arg: &[u8],
        data: &[u8],
        capacity: usize,
    ) -> Result<(i32, Vec<u8>), Box<dyn std::error::Error>> {
        let v = self.ram.as_volatile_slice();
        let unique = u64::from(self.base) + 1;
        let mut h = [0; 40];
        h[..4].copy_from_slice(&((40 + arg.len() + data.len()) as u32).to_le_bytes());
        h[4..8].copy_from_slice(&op.to_le_bytes());
        h[8..16].copy_from_slice(&unique.to_le_bytes());
        h[16..24].copy_from_slice(&node.to_le_bytes());
        h[24..28].copy_from_slice(&OWNER.0.to_le_bytes());
        h[28..32].copy_from_slice(&OWNER.1.to_le_bytes());
        for (at, bytes) in [
            (HEADER, h.as_slice()),
            (ARG, arg),
            (INPUT, data),
            (OUT, &[CANARY; 16]),
            (BODY, &[CANARY; 128]),
        ] {
            v.write_slice(bytes, at)?;
        }
        let spans: Vec<_> = [
            (HEADER, 40, false),
            (ARG, arg.len(), false),
            (INPUT, data.len(), false),
            (OUT, 16, true),
            (BODY, capacity, true),
        ]
        .into_iter()
        .filter(|(_, n, _)| *n != 0)
        .collect();
        for (i, &(at, len, write)) in spans.iter().enumerate() {
            let mut d = [0; 16];
            d[..8].copy_from_slice(&(GPA + at as u64).to_le_bytes());
            d[8..12].copy_from_slice(&(len as u32).to_le_bytes());
            let flags = u16::from(i + 1 < spans.len()) + 2 * u16::from(write);
            d[12..14].copy_from_slice(&flags.to_le_bytes());
            d[14..].copy_from_slice(&((i + 1) as u16).to_le_bytes());
            v.write_slice(&d, i * 16)?;
        }
        let slot = usize::from(self.base % 8);
        self.base += 1;
        v.write_slice(&0u16.to_le_bytes(), AV + 4 + 2 * slot)?;
        v.store(self.base.to_le(), AV + 2, Ordering::Release)?;
        let turn = export.service_turn()?;
        assert_eq!(turn.hiprio, 0);
        assert_eq!(turn.requests?, self.base);
        let idx: u16 = v.load(USED + 2, Ordering::Acquire)?;
        assert_eq!(u16::from_le(idx), self.base);
        let mut used = [0; 8];
        v.read_slice(&mut used, USED + 4 + slot * 8)?;
        let mut hdr = [0; 16];
        v.read_slice(&mut hdr, OUT)?;
        assert_eq!(&used[..4], &0u32.to_le_bytes());
        assert_eq!(used[4..], hdr[..4]);
        assert_eq!(hdr[8..], unique.to_le_bytes());
        let n = u32::from_le_bytes(hdr[..4].try_into()?) as usize;
        assert!((16..=16 + capacity).contains(&n));
        let mut body = [0; 128];
        v.read_slice(&mut body, BODY)?;
        assert!(body[n - 16..].iter().all(|b| *b == CANARY));
        Ok((
            i32::from_le_bytes(hdr[4..8].try_into()?),
            body[..n - 16].to_vec(),
        ))
    }
}

pub(super) fn write_recovery(
    sim: &std::ffi::OsStr,
    id: MemberIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let fs = DatasetId([31; 16]);
    let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64)?;
    p.create_filesystem(fs)?;
    let root = p.create_file(fs, b"file", b"initial")?;
    drop(p);
    let config = || FilePortExportConfig {
        path: &path,
        member: id,
        dataset: fs,
        root,
        grants: FileGrants::WRITE,
        guest_owner: OWNER,
        guest_open_abi: GuestOpenAbi::Strict,
        max_nodes: 2,
    };
    let (guest, mem) = Guest::new()?;
    guest
        .ram
        .as_volatile_slice()
        .store(1u16.to_le(), USED + 2, Ordering::Release)?;
    let (port, refused) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
    assert!(FileExport::open_with_file_port(config(), mem, port).is_err());
    assert!(refused.lock().unwrap().owner.is_none());
    assert_eq!(MemberReader::open(&path, id)?.recover_root(0)?.stamp, root);
    let (mut guest, mem) = Guest::new()?;
    let (port, probe) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
    let mut export = FileExport::open_with_file_port(config(), mem, port)?;
    let mut init = [0u8; 64];
    init[..4].copy_from_slice(&7u32.to_le_bytes());
    init[4..8].copy_from_slice(&41u32.to_le_bytes());
    let (errno, body) = guest.request(&mut export, 26, 0, &init, &[], 64)?;
    assert_eq!((errno, body.len()), (0, 64));
    let (errno, body) = guest.request(&mut export, 1, 1, b"file\0", &[], 128)?;
    assert_eq!((errno, body.len()), (0, 128));
    let node = u64::from_le_bytes(body[..8].try_into()?);
    assert_eq!(node, root.generation.get());
    let mut open = [0; 8];
    open[0] = 2;
    let (errno, body) = guest.request(&mut export, 14, node, &open, &[], 16)?;
    assert_eq!((errno, body.len()), (0, 16));
    let fh = &body[..8];
    let mut write = [0; 40];
    write[..8].copy_from_slice(fh);
    write[16] = 7;
    write[32] = 2;
    assert_eq!(
        guest.request(&mut export, 16, node, &write, b"written", 8)?,
        (0, 7u64.to_le_bytes().to_vec())
    );
    let mut sync = [0; 16];
    sync[..8].copy_from_slice(fh);
    assert_eq!(
        guest.request(&mut export, 20, node, &sync, &[], 0)?,
        (0, vec![])
    );
    {
        let mut f = probe.lock().unwrap();
        f.target = Some(PoolTree::Catalog);
        f.armed = true;
    }
    assert_eq!(
        guest.request(&mut export, 16, node, &write, b"discard", 8)?,
        (-5, vec![])
    );
    assert!(probe.lock().unwrap().injected);
    let starts = probe.lock().unwrap().starts;
    assert_eq!(
        guest.request(&mut export, 16, node, &write, b"retried", 8)?,
        (-5, vec![])
    );
    assert_eq!(
        guest.request(&mut export, 20, node, &sync, &[], 0)?,
        (-5, vec![])
    );
    assert_eq!(probe.lock().unwrap().starts, starts);
    drop(export);
    let mut ro = AttachedNamespace::read_only(&path, id, fs, 0)?;
    assert_eq!(
        ro.barrier(None)?.generation,
        root.generation.checked_add(2).unwrap()
    );
    let file = ro.lookup(b"file")?;
    assert_eq!(ro.read(file, 0, 20)?, b"written");
    println!("Guest split-ring WRITE and FSYNC acknowledged only committed bytes; lost catalog completion and retry returned EIO without a count");
    Ok(())
}
