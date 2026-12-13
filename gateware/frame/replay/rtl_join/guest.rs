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
const PAGE: usize = 4096;
const OUT: usize = INPUT + PAGE;
const BODY: usize = OUT + 16;
const OWNER: (u32, u32) = (1033, 2949);
const CANARY: u8 = 0x97;
struct Guest {
    ram: MmapRegion<()>,
    base: u16,
    priority: u16,
}
impl Guest {
    fn new() -> Result<(Self, FileQueueMemory), Box<dyn std::error::Error>> {
        let file = tempfile::tempfile()?;
        file.set_len((BODY + PAGE) as u64)?;
        let map =
            || MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), 0), BODY + PAGE);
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
                priority: 0,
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
        let unique = u64::from(self.base) + 1;
        let mut h = [0; 40];
        h[..4].copy_from_slice(&((40 + arg.len() + data.len()) as u32).to_le_bytes());
        h[4..8].copy_from_slice(&op.to_le_bytes());
        h[8..16].copy_from_slice(&unique.to_le_bytes());
        h[16..24].copy_from_slice(&node.to_le_bytes());
        h[24..28].copy_from_slice(&OWNER.0.to_le_bytes());
        h[28..32].copy_from_slice(&OWNER.1.to_le_bytes());
        let reply = self.submit(export, &h, arg, data, capacity)?;
        Ok((
            i32::from_le_bytes(reply[4..8].try_into()?),
            reply[16..].to_vec(),
        ))
    }

    fn submit(
        &mut self,
        export: &mut FileExport,
        h: &[u8],
        arg: &[u8],
        data: &[u8],
        capacity: usize,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        if h.len() != 40 || arg.len() > INPUT - ARG || data.len() > OUT - INPUT || capacity > PAGE {
            return Err("packet exceeds file replay mapping".into());
        }
        let v = self.ram.as_volatile_slice();
        for (at, bytes) in [
            (HEADER, h),
            (ARG, arg),
            (INPUT, data),
            (OUT, &[CANARY; 16]),
            (BODY, &[CANARY; PAGE]),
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
        assert_eq!(turn.hiprio, self.priority);
        assert_eq!(turn.requests?, self.base);
        let idx: u16 = v.load(USED + 2, Ordering::Acquire)?;
        assert_eq!(u16::from_le(idx), self.base);
        let mut used = [0; 8];
        v.read_slice(&mut used, USED + 4 + slot * 8)?;
        let mut hdr = [0; 16];
        v.read_slice(&mut hdr, OUT)?;
        assert_eq!(&used[..4], &0u32.to_le_bytes());
        assert_eq!(used[4..], hdr[..4]);
        assert_eq!(hdr[8..], h[8..16]);
        let n = u32::from_le_bytes(hdr[..4].try_into()?) as usize;
        assert!((16..=16 + capacity).contains(&n));
        let mut body = [0; PAGE];
        v.read_slice(&mut body, BODY)?;
        assert!(body[n - 16..].iter().all(|b| *b == CANARY));
        let mut reply = hdr.to_vec();
        reply.extend_from_slice(&body[..n - 16]);
        Ok(reply)
    }

    fn forget(
        &mut self,
        export: &mut FileExport,
        packet: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        if packet.len() != 48 {
            return Err("replay expects a single FORGET".into());
        }
        let v = self.ram.as_volatile_slice();
        let mut desc = [0; 16];
        desc[..8].copy_from_slice(&(GPA + HEADER as u64).to_le_bytes());
        desc[8] = 48;
        v.write_slice(packet, HEADER)?;
        v.write_slice(&desc, 128)?;
        let slot = usize::from(self.priority % 4);
        self.priority += 1;
        v.write_slice(&[0; 2], 356 + 2 * slot)?;
        v.store(self.priority.to_le(), 354, Ordering::Release)?;
        let turn = export.service_turn()?;
        assert_eq!(turn.hiprio, self.priority);
        assert_eq!(turn.requests?, self.base);
        let idx: u16 = v.load(626, Ordering::Acquire)?;
        assert_eq!(u16::from_le(idx), self.priority);
        let mut used = [1; 8];
        v.read_slice(&mut used, 628 + slot * 8)?;
        assert_eq!(used, [0; 8]);
        Ok(())
    }
}

/// The peer hands the unmodified FUSE packet to a second, file-backed
/// ring pair. Mutations pass through the same clocked Join as recovery.
pub(super) struct Attachment {
    guest: Guest,
    export: FileExport,
}

impl Attachment {
    pub fn open(
        sim: Simulator<'_>,
        path: &std::path::Path,
        member: MemberIdentity,
        dataset: DatasetId,
        root: RootStamp,
        linux: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let (guest, mem) = Guest::new()?;
        let (port, _) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
        let config = FilePortExportConfig {
            path,
            member,
            dataset,
            root,
            grants: FileGrants::WRITE,
            guest_owner: if linux { (0, 0) } else { OWNER },
            guest_open_abi: if linux {
                GuestOpenAbi::LinuxX86_64
            } else {
                GuestOpenAbi::Strict
            },
            max_nodes: 2,
        };
        let export = FileExport::open_with_file_port(config, mem, port)?;
        Ok(Self { guest, export })
    }

    pub fn dispatch(
        &mut self,
        packet: &[u8],
        capacity: usize,
        priority: bool,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        if priority {
            self.guest.forget(&mut self.export, packet)?;
            return Ok(vec![]);
        }
        let (header, bytes) = packet.split_at_checked(40).ok_or("short FUSE request")?;
        let (arg, data) = if header[4..8] == 16u32.to_le_bytes() {
            bytes.split_at_checked(40).ok_or("short WRITE")?
        } else {
            (bytes, &[][..])
        };
        self.guest.submit(
            &mut self.export,
            header,
            arg,
            data,
            capacity.checked_sub(16).ok_or("short FUSE grant")?,
        )
    }
}

pub(super) fn write_recovery(
    sim: Simulator<'_>,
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
