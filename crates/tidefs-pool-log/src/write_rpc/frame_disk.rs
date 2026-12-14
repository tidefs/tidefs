// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable canonical frames. This tier owns neither identity nor authority.
use rustix::fs::{fstatfs, openat2, Mode, OFlags, ResolveFlags};
use std::{fs::File, io, os::unix::fs::{FileExt, MetadataExt}, path::Path};
use tidefs_canonical_frame::{encode_into, verify, FrameRef, FRAME_BYTES};
use tidefs_local_member::{DisposableFrames, PackDirectory, PackQuotaCeilings, PackQuotaIdentity};

const SLOTS: usize = 16;
const BYTES: u64 = (SLOTS * FRAME_BYTES) as u64;
#[repr(align(4096))]
struct Sector([u8; FRAME_BYTES]);

/// Holds node pages and an empty disposable extent, but cannot serve data.
pub struct FrameDiskReservation {
    scope: tidefs_delegation_rpc::Scope,
    frames: DiskFrames,
}

impl FrameDiskReservation {
    pub fn reserve(path: &Path, scope: tidefs_delegation_rpc::Scope, identity: PackQuotaIdentity,
        ceilings: PackQuotaCeilings) -> io::Result<Self> {
        Ok(Self { scope, frames: DiskFrames::open(path, scope, identity, ceilings)? })
    }

    pub(super) fn bind(self, scope: tidefs_delegation_rpc::Scope) -> io::Result<DiskFrames> {
        if self.scope != scope {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(self.frames)
    }
}

pub(super) struct DiskFrames {
    extent: DisposableFrames,
    populated: u16,
    hits: u64,
    rejected: u64,
    fills: u64,
}

fn local_disk(namespace: &Path) -> bool {
    let link_names = |path, name: &str| {
        std::fs::read_link(path).is_ok_and(|target| target.file_name().is_some_and(|n| n == name))
    };
    if link_names(namespace.join("device/driver"), "virtio_blk") {
        return true;
    }
    // An NVMe namespace points to its controller, not to the PCI
    // device that owns the driver. Do not follow a fabric transport.
    let controller = namespace.join("device");
    std::fs::read_to_string(controller.join("transport")).is_ok_and(|t| t.trim() == "pcie")
        && link_names(controller.join("device/subsystem"), "pci")
        && link_names(controller.join("device/driver"), "nvme")
}

// Only failures which make the backing unusable retire the extent. A
// short read, failed authentication or transient error just misses this slot.
fn terminal(error: &io::Error) -> bool {
    use rustix::io::Errno;
    [Errno::IO, Errno::NODEV, Errno::NXIO].into_iter()
        .any(|err| error.raw_os_error() == Some(err.raw_os_error()))
}

impl DiskFrames {
    pub(super) fn open(path: &Path, scope: tidefs_delegation_rpc::Scope, identity: PackQuotaIdentity,
        ceilings: PackQuotaCeilings) -> io::Result<Self> {
        let flags = OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let dir = File::from(openat2(rustix::fs::CWD, path, OFlags::RDONLY | OFlags::DIRECTORY | flags,
            Mode::empty(), ResolveFlags::NO_SYMLINKS)?);
        let stat = dir.metadata()?;
        // Experiment: a private ext4 filesystem directly on a local disk
        // (including virtio-blk). Refuse loop, NBD, ublk, dm and other stacks.
        if stat.uid() != 0 || stat.mode() & 0o077 != 0 || fstatfs(&dir)?.f_type as u32 != 0xef53 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut dev = std::fs::canonicalize(format!("/sys/dev/block/{}:{}",
            rustix::fs::major(stat.dev()), rustix::fs::minor(stat.dev())))?;
        if dev.join("partition").try_exists()? { dev.pop(); }
        if !local_disk(&dev) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let extent = PackDirectory::reserve_disposable_frames(dir, scope.pool, scope.dataset,
            identity, ceilings, BYTES).map_err(|e| match e {
                tidefs_local_member::Error::Io(e) => e,
                other => io::Error::other(other),
            })?;
        Ok(Self { extent, populated: 0, hits: 0, rejected: 0, fills: 0 })
    }

    fn location(reference: FrameRef) -> (u16, u64) {
        let slot = (reference.key.ordinal % SLOTS as u64) as usize;
        (1 << slot, (slot * FRAME_BYTES) as u64)
    }

    pub(super) fn read(&mut self, reference: FrameRef, dst: &mut [u8]) -> io::Result<bool> {
        let (bit, offset) = Self::location(reference);
        if self.populated & bit == 0 { return Ok(false); }
        let mut sector = Sector([0; FRAME_BYTES]);
        let read = self.extent.file().read_at(&mut sector.0, offset);
        if matches!(read, Ok(FRAME_BYTES)) {
            if let Ok(bytes) = verify(&reference, &sector.0) {
                dst.copy_from_slice(bytes);
                self.hits = self.hits.saturating_add(1);
                return Ok(true);
            }
        }
        self.populated &= !bit;
        self.rejected = self.rejected.saturating_add(1);
        match read {
            Err(e) if terminal(&e) => Err(e),
            _ => Ok(false),
        }
    }

    pub(super) fn fill(&mut self, reference: FrameRef, bytes: &[u8]) -> io::Result<()> {
        let (bit, offset) = Self::location(reference);
        let mut sector = Sector([0; FRAME_BYTES]);
        if encode_into(reference.key, bytes, &mut sector.0) != Ok(reference) { return Ok(()); }
        self.populated &= !bit;
        match self.extent.file().write_at(&sector.0, offset) {
            Ok(FRAME_BYTES) => {
                self.populated |= bit;
                self.fills = self.fills.saturating_add(1);
            }
            Err(e) if terminal(&e) => return Err(e),
            _ => (),
        }
        Ok(())
    }

}

impl Drop for DiskFrames {
    fn drop(&mut self) {
        eprintln!("cluster frame disk: bytes={BYTES} hits={} rejected={} fills={}", self.hits, self.rejected, self.fills);
    }
}
