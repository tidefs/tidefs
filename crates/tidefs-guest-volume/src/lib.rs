// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest block requests bound to a pinned reader or an exclusive stable writer.
#![forbid(unsafe_code)]
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
};
use tidefs_guest_ring::{Binding, Reply, Request};
use tidefs_local_member::{
    AttachedVolume, DatasetId, Error, MemberIdentity, ReadOnlyVolume, RootExpectation, RootStamp,
};
mod plan;
use plan::{plan, Action};

fn linux_sectors(bytes: u64) -> Result<u64, Error> {
    tidefs_local_member::linux_block_sectors(bytes).ok_or(Error::ProfileLimit)
}
/// Stable guest identity derived from the canonical pool and dataset.
pub fn volume_serial(pool: [u8; 16], volume: DatasetId) -> [u8; 20] {
    let mut hash = blake3::Hasher::new_derive_key("TideFS virtio-blk serial v1");
    hash.update(&pool);
    hash.update(&volume.0);
    let mut serial = [0; 20];
    serial.copy_from_slice(&hash.finalize().to_hex().as_bytes()[..20]);
    serial
}

pub struct ReadOnlyExport {
    volume: ReadOnlyVolume,
    sectors: u64,
    serial: [u8; 20],
    flush: bool,
}
impl ReadOnlyExport {
    /// Acquire shared custody, verify the member against the floor and optional digest, and select
    /// exactly one volume before publishing any guest-visible identity.
    pub fn open(
        path: &Path,
        id: MemberIdentity,
        volume: DatasetId,
        expectation: impl Into<RootExpectation>,
        flush_negotiated: bool,
    ) -> Result<Self, Error> {
        Self::from_member(
            tidefs_local_member::MemberReader::open(path, id)?,
            volume,
            expectation.into(),
            flush_negotiated,
        )
    }
    pub fn from_member(
        reader: tidefs_local_member::MemberReader,
        volume: DatasetId,
        expectation: RootExpectation,
        flush_negotiated: bool,
    ) -> Result<Self, Error> {
        let pool = reader.identity().pool;
        let attachment = ReadOnlyVolume::from_member(reader, volume, expectation)?;
        let serial = volume_serial(pool, volume);
        let sectors = linux_sectors(attachment.capacity())?;
        Ok(Self {
            sectors,
            volume: attachment,
            serial,
            flush: flush_negotiated,
        })
    }
    /// Called by the synchronous transport when binding the negotiated feature set.
    pub fn negotiate_flush(&mut self, enabled: bool) {
        self.flush = enabled;
    }
    pub fn sectors(&self) -> u64 {
        self.sectors
    }
    pub fn capacity(&self) -> u64 {
        self.volume.capacity()
    }
    pub fn stamp(&self) -> RootStamp {
        self.volume.stamp()
    }
    pub fn serial(&self) -> [u8; 20] {
        self.serial
    }
    /// Return true only if a head was actually returned on the used ring.
    /// A guest request error is a status completion; a ring error is terminal.
    pub fn serve_one(&self, ring: &mut Binding<'_>) -> io::Result<bool> {
        ring.serve_one(|r| Ok(self.handle(r)))
    }
    fn handle(&self, r: Request) -> Reply {
        let action = plan(
            r.kind,
            r.sector,
            r.input.len() as u64,
            r.output_len as u64,
            self.volume.capacity(),
            self.flush,
        );
        answer(action, self.serial, |at, len| {
            self.volume.read(at, len).map_err(io::Error::other)
        })
    }
}
fn answer(
    action: Action,
    serial: [u8; 20],
    read: impl FnOnce(u64, usize) -> io::Result<Vec<u8>>,
) -> Reply {
    match action {
        Action::Read(at, len) => match read(at, len as usize) {
            Ok(b) if b.len() == len as usize => Reply::Ok(b),
            _ => Reply::IoError,
        },
        Action::Id => Reply::Ok(serial.to_vec()),
        Action::Empty => Reply::Ok(Vec::new()),
        Action::IoError => Reply::IoError,
        Action::Unsupported => Reply::Unsupported,
    }
}

/// One fixed volume, one exclusive writer, with stable-on-write even without FLUSH.
pub struct StableExport {
    _worker: Option<tidefs_local_member::ReclaimWorker>,
    volume: Arc<Mutex<AttachedVolume>>,
    sectors: u64,
    serial: [u8; 20],
    flush: bool,
}
impl StableExport {
    pub fn open(
        path: &Path,
        id: MemberIdentity,
        volume: DatasetId,
        minimum: u64,
        digest: [u8; 32],
    ) -> Result<Self, Error> {
        Self::open_reserved(path, id, volume, minimum, digest, || Ok(())).map(|(disk, ())| disk)
    }
    pub fn open_reserved<R>(
        path: &Path,
        id: MemberIdentity,
        volume: DatasetId,
        minimum: u64,
        digest: [u8; 32],
        reserve: impl FnOnce() -> io::Result<R>,
    ) -> Result<(Self, R), Error> {
        Self::open_reserved_with_pack(path, id, volume, minimum, digest, None, reserve)
    }
    pub fn open_reserved_with_pack<R>(
        path: &Path,
        id: MemberIdentity,
        volume: DatasetId,
        minimum: u64,
        digest: [u8; 32],
        pack: Option<&Path>,
        reserve: impl FnOnce() -> io::Result<R>,
    ) -> Result<(Self, R), Error> {
        let (bound, (sectors, resource), worker) = AttachedVolume::open_scheduled_with_pack(
            path,
            id,
            volume,
            RootExpectation {
                minimum_generation: minimum,
                expected_digest: Some(digest),
            },
            pack,
            linux_sectors,
            |sectors| Ok((sectors, reserve()?)),
        )?;
        Ok((
            Self::bound(bound, sectors, volume_serial(id.pool, volume), worker),
            resource,
        ))
    }
    /// A supervisor-selected private file port, not a feature requested by the guest.
    pub fn open_with_file_port(
        path: &Path,
        id: MemberIdentity,
        volume: DatasetId,
        root: RootStamp,
        port: Box<dyn tidefs_local_member::FileJoinPort>,
    ) -> Result<Self, Error> {
        Self::open_reserved_with_file_port(path, id, volume, root, port, || Ok(()))
            .map(|(disk, ())| disk)
    }
    pub fn open_reserved_with_file_port<R>(
        path: &Path,
        id: MemberIdentity,
        volume: DatasetId,
        root: RootStamp,
        port: Box<dyn tidefs_local_member::FileJoinPort>,
        reserve: impl FnOnce() -> io::Result<R>,
    ) -> Result<(Self, R), Error> {
        let (bound, (sectors, resource), worker) =
            AttachedVolume::open_scheduled_reserved_with_file_port(
                path,
                id,
                volume,
                root,
                port,
                linux_sectors,
                |sectors| Ok((sectors, reserve()?)),
            )?;
        Ok((
            Self::bound(bound, sectors, volume_serial(id.pool, volume), worker),
            resource,
        ))
    }
    fn bound(
        volume: Arc<Mutex<AttachedVolume>>,
        sectors: u64,
        serial: [u8; 20],
        worker: Option<tidefs_local_member::ReclaimWorker>,
    ) -> Self {
        Self {
            _worker: worker,
            volume,
            sectors,
            serial,
            flush: false,
        }
    }
    pub fn sectors(&self) -> u64 {
        self.sectors
    }
    pub fn capacity(&self) -> u64 {
        self.sectors * 512
    }
    pub fn negotiate_flush(&mut self, enabled: bool) {
        self.flush = enabled;
    }
    pub fn serve_one(&mut self, ring: &mut Binding<'_>) -> io::Result<bool> {
        ring.serve_one(|r| Ok(self.handle(r)))
    }
    fn handle(&mut self, r: Request) -> Reply {
        let Ok(mut volume) = self.volume.lock() else {
            return Reply::IoError;
        };
        stable_request(r, self.capacity(), self.serial, self.flush, &mut *volume)
    }
}

/// The carrier does not cache or acknowledge writes. Implementations must not
/// return success before a stable receipt and must refuse an unsettled flush.
pub trait StableIo {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>>;
    fn write_at(&mut self, at: u64, bytes: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
}
impl StableIo for AttachedVolume {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        self.read(at, len).map_err(io::Error::other)
    }
    fn write_at(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        self.write(at, bytes).map(|_| ()).map_err(io::Error::other)
    }
    fn flush(&mut self) -> io::Result<()> {
        AttachedVolume::flush(self)
            .map(|_| ())
            .map_err(io::Error::other)
    }
}
/// Use the same checked descriptor-to-operation mapping as a local writer.
pub fn stable_request(
    r: Request,
    capacity: u64,
    serial: [u8; 20],
    flush: bool,
    backend: &mut dyn StableIo,
) -> Reply {
    mediated_request(r, capacity, serial, flush, true, backend)
}

/// The read-only path never enters the backend's mutation callbacks, even
/// when the peer posts a write despite negotiation. Flush is then a no-op.
pub fn mediated_request(
    r: Request,
    capacity: u64,
    serial: [u8; 20],
    flush: bool,
    writable: bool,
    backend: &mut dyn StableIo,
) -> Reply {
    if r.kind == 1 && writable {
        let Action::Read(at, _) = include!("write_address.inc") else {
            return Reply::IoError;
        };
        // No guest payload or success status has been published at this point.
        let result = backend.write_at(at, &r.input);
        return include!("stable_reply.inc");
    }
    let action = plan(
        r.kind,
        r.sector,
        r.input.len() as u64,
        r.output_len as u64,
        capacity,
        flush,
    );
    if writable && matches!(action, Action::Empty) {
        let result = backend.flush();
        return include!("stable_reply.inc");
    }
    answer(action, serial, |at, len| backend.read_at(at, len))
}
