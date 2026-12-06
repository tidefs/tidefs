// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One read-only guest service bound to one recovered canonical volume.
#![forbid(unsafe_code)]
use std::{io, path::Path};
use tidefs_guest_ring::{Binding, Reply, Request};
use tidefs_local_member::{DatasetId, Error, MemberIdentity, ReadOnlyVolume, RootStamp};
mod plan;
use plan::{plan, Action};

pub struct ReadOnlyExport {
    volume: ReadOnlyVolume,
    sectors: u64,
    serial: [u8; 20],
    flush: bool,
}
impl ReadOnlyExport {
    /// Acquire shared custody, verify the member and recovery floor, and select
    /// exactly one volume before publishing any guest-visible identity.
    pub fn open(
        path: &Path,
        id: MemberIdentity,
        volume: DatasetId,
        minimum_generation: u64,
        flush_negotiated: bool,
    ) -> Result<Self, Error> {
        let attachment = ReadOnlyVolume::open(path, id, volume, minimum_generation)?;
        let mut hash = blake3::Hasher::new_derive_key("TideFS virtio-blk serial v1");
        hash.update(&id.pool);
        hash.update(&volume.0);
        let mut serial = [0; 20];
        serial.copy_from_slice(&hash.finalize().to_hex().as_bytes()[..20]);
        let bytes = attachment.capacity();
        let sectors = include!("guest_capacity.inc").ok_or(Error::ProfileLimit)?;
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
        match plan(
            r.kind,
            r.sector,
            r.input.len() as u64,
            r.output_len as u64,
            self.volume.capacity(),
            self.flush,
        ) {
            Action::Read(at, len) => match self.volume.read(at, len as usize) {
                Ok(b) if b.len() == len as usize => Reply::Ok(b),
                _ => Reply::IoError,
            },
            Action::Id => Reply::Ok(self.serial.to_vec()),
            Action::Empty => Reply::Ok(Vec::new()),
            Action::IoError => Reply::IoError,
            Action::Unsupported => Reply::Unsupported,
        }
    }
}
