// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Non-evicting local pack store. Pathnames are not indexes: only a trusted
//! pack receipt and independently expected frame reference authorize a read.
use super::{import, Error, FrameRef, BLOCK, FRAME_BYTES};
use rustix::fs::{openat, Mode, OFlags};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
};
use tidefs_canonical_frame::verify;

#[path = "pack_retire.rs"]
mod retire;
#[path = "pack_custody.rs"]
mod custody;
#[cfg(target_os = "linux")]
#[path = "pack_node_custody.rs"]
mod node_custody;
#[cfg(target_os = "linux")]
pub use node_custody::configure_node_pack_pages;
pub use retire::Retirement;
use retire::{PackPin, Pending};
use std::sync::{Arc, Mutex};
#[derive(Clone, Copy, Debug)]
pub struct PackTarget(u32);
impl PackTarget {
    /// Total object bytes, including one header frame. This first profile is bounded to 16 MiB.
    pub fn from_bytes(bytes: u64) -> Result<Self, Error> {
        if !(2 * BLOCK..=16 * 1024 * 1024).contains(&bytes) || bytes % BLOCK != 0 {
            return Err(Error::InvalidPackTarget);
        }
        Ok(Self((bytes / BLOCK - 1) as u32))
    }
    pub(crate) fn frames(self) -> usize {
        self.0 as usize
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PackId([u8; 32]);
impl PackId {
    pub fn name(self) -> String {
        format!("{}.tpack", blake3::Hash::from_bytes(self.0).to_hex())
    }
}
#[derive(Clone, Debug)]
pub struct PackedFrame {
    pin: Arc<PackPin>,
    pub(crate) id: PackId,
    pub(crate) slot: u32,
    pub(crate) frame: FrameRef,
}
impl PackedFrame {
    pub(super) fn pack_frames(&self) -> usize {
        self.pin.body_frames()
    }

    pub(super) fn adjacent_at(&self, next: &Self, distance: u32) -> bool {
        self.id == next.id
            && Arc::ptr_eq(&self.pin, &next.pin)
            && self.slot.checked_add(distance) == Some(next.slot)
    }
    pub fn pack(&self) -> PackId {
        self.id
    }
    pub fn slot(&self) -> u32 {
        self.slot
    }
    pub fn expected(&self) -> FrameRef {
        self.frame
    }
}
/// The operator retains exclusive custody of this directory and its ancestors.
/// No discovery or adoption by filename. Whole or partial objects
/// left by failure are not placements. Readers never infer trust from a name.
pub struct PackDirectory {
    dir: File,
    pending: Arc<Pending>,
    reaper: Mutex<()>,
    pid: u32,
    custody: Option<Arc<custody::Budget>>,
    #[cfg(target_os = "linux")]
    node_custody: Option<node_custody::Budget>,
    #[cfg(target_os = "linux")]
    quota: Option<PackQuotaIdentity>,
    #[cfg(target_os = "linux")]
    quota_ceilings: Option<PackQuotaCeilings>,
    #[cfg(target_os = "linux")]
    inode_ceilings: Option<PackQuotaCeilings>,
    #[cfg(target_os = "linux")]
    quota_owner: Option<QuotaOwnerMarker>,
}

/// One anonymous extent with disk quota and node page custody. Close the
/// inode before releasing the range, then release the directory last.
#[cfg(target_os = "linux")]
pub struct DisposableFrames {
    file: File,
    _pages: node_custody::Lease,
    _directory: PackDirectory,
}

#[cfg(target_os = "linux")]
impl DisposableFrames {
    pub fn file(&self) -> &File {
        &self.file
    }
}

/// Expected Linux quota identities, not a declaration of active limits.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
pub struct PackQuotaIdentity {
    pub project: std::num::NonZeroU32,
    pub group: std::num::NonZeroU32,
}

/// Maximum operator-approved project and group quotas in the caller’s units.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
pub struct PackQuotaCeilings {
    pub project: std::num::NonZeroU64,
    pub group: std::num::NonZeroU64,
}

#[cfg(target_os = "linux")]
impl PackQuotaIdentity {
    fn check(self, file: &File, directory: bool) -> Result<(), Error> {
        let (project, inherit_project) = tidefs_linux_fsverity::project_identity(file)
            .map_err(|error| io::Error::other(format!("cannot check auxiliary pack quota identity: {error}")))?;
        let meta = file.metadata()?;
        let inherits = inherit_project && meta.mode() & libc::S_ISGID != 0;
        if project != self.project.get() || meta.gid() != self.group.get() || (directory && !inherits) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!(
                "auxiliary pack quota identity mismatch: expected project {} and group {}; got project {} and group {}{}",
                self.project, self.group, project, meta.gid(),
                if directory && !inherits { " (missing project or group inheritance)" } else { "" },
            )).into());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
struct QuotaOwnerMarker {
    bytes: [u8; 96],
    len: usize,
}

#[cfg(target_os = "linux")]
impl QuotaOwnerMarker {
    fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

#[cfg(target_os = "linux")]
fn quota_owner(dir: &File) -> Result<Option<QuotaOwnerMarker>, Error> {
    let mut bytes = [0; 96];
    match rustix::fs::fgetxattr(dir, "user.tidefs.pack-quota-owner", &mut bytes[..]) {
        Ok(len) => Ok(Some(QuotaOwnerMarker { bytes, len })),
        Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => Ok(None),
        Err(error) => Err(io::Error::other(format!("cannot read auxiliary pack quota owner: {error}")).into()),
    }
}

#[cfg(target_os = "linux")]
fn quota_owner_value(pool: [u8; 16], volume: [u8; 16], quota: PackQuotaIdentity) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(96);
    out.push_str("v1:");
    for id in [pool, volume] {
        for byte in id {
            write!(&mut out, "{byte:02x}").expect("writing to String cannot fail");
        }
        out.push(':');
    }
    write!(&mut out, "{}:{}", quota.project, quota.group).expect("writing to String cannot fail");
    out
}

#[cfg(target_os = "linux")]
fn quota_owner_mismatch() -> Error {
    io::Error::new(io::ErrorKind::PermissionDenied,
        "auxiliary pack quota owner mismatch: expected the requested Pool, volume and explicit quota IDs").into()
}

#[cfg(target_os = "linux")]
pub(super) fn respect_local_quota() -> rustix::io::Result<()> {
    use rustix::thread::{capabilities, set_capabilities, CapabilitySet};

    let current = capabilities(None)?;
    let mut restricted = current;
    restricted.effective.remove(CapabilitySet::SYS_RESOURCE);
    restricted.permitted.remove(CapabilitySet::SYS_RESOURCE);
    restricted.inheritable.remove(CapabilitySet::SYS_RESOURCE);
    if restricted != current {
        set_capabilities(None, restricted)?;
    }
    Ok(())
}

fn is_capacity_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EDQUOT | libc::ENOSPC))
}

pub(super) fn prepare_error(error: io::Error) -> Error {
    // Only the Linux temporary file is anonymous.
    if cfg!(target_os = "linux") && is_capacity_error(&error) {
        return Error::AnonymousPackCapacity(error);
    }
    error.into()
}
fn stage_io_error(error: io::Error) -> Error {
    // These transfers precede link. Only Linux stages on an unnamed inode.
    if cfg!(target_os = "linux") && error.raw_os_error() == Some(libc::EIO) {
        return Error::AnonymousPackIo(error);
    }
    prepare_error(error)
}
fn linked_readback_error(error: Error) -> Error {
    match error {
        Error::Io(error) => Error::LinkedPackReadback(error),
        error => error,
    }
}

/// Keep one verified pack header and descriptor for the current range.
/// The receipt pin remains live until the descriptor is dropped.
pub(super) struct PackRead<'a> {
    dir: &'a PackDirectory,
    opened: Option<CheckedPack<'a>>,
    rejected_pack: Option<(PackId, &'a PackPin)>,
    missing_pack: Option<(PackId, &'a PackPin)>,
    span: Vec<u8>,
    span_start: u32,
    span_failed: bool,
}
pub(super) const PACK_READ_SPAN: u32 = 8;
struct CheckedPack<'a> {
    pin: &'a PackPin,
    id: PackId,
    file: File,
    count: u32,
}
impl<'a> PackRead<'a> {
    fn read_header(&mut self, p: &'a PackedFrame, file: &File, bytes: &mut [u8]) -> Result<(), Error> {
        // A failed exact header transfer leaves no verified header for any
        // frame in this pack. Neither a wide read nor a body read can set it.
        file.read_exact_at(bytes, 0).inspect_err(|_| {
            self.rejected_pack = Some((p.id, p.pin.as_ref()));
        })?;
        Ok(())
    }

    fn check_header(&mut self, p: &'a PackedFrame, bytes: &[u8], len: u64) -> Result<u32, Error> {
        PackDirectory::check_header(bytes, len, p.id).inspect_err(|_| {
            self.rejected_pack = Some((p.id, p.pin.as_ref()));
        })
    }

    pub(super) fn with_frame<T>(
        &mut self,
        p: &'a PackedFrame,
        width: impl FnOnce() -> u32,
        consume: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, Error> {
        if self
            .opened
            .as_ref()
            .is_none_or(|o| !std::ptr::eq(o.pin, Arc::as_ref(&p.pin)) || o.id != p.id)
        {
            if self.rejected_pack.is_some_and(|(id, pin)| {
                id == p.id && std::ptr::eq(pin, p.pin.as_ref())
            }) {
                return Err(Error::InvalidPack);
            }
            if self.missing_pack.is_some_and(|(id, pin)| {
                id == p.id && std::ptr::eq(pin, p.pin.as_ref())
            }) {
                return Err(io::Error::from_raw_os_error(libc::ENOENT).into());
            }
            self.opened = None;
            self.span.clear();
            let (file, len) = self.dir.open_pinned(p.id, &p.pin, || {
                // The name resolved to a different inode. No frame in
                // this request can use that observation as a pack receipt.
                self.rejected_pack = Some((p.id, p.pin.as_ref()));
            }).inspect_err(|error| {
                // A missing name affects the whole receipt, unlike a failed
                // frame read. Discard this hint with the request.
                if matches!(error, Error::Io(e) if e.raw_os_error() == Some(libc::ENOENT)) {
                    self.missing_pack = Some((p.id, p.pin.as_ref()));
                }
            })?;
            if p.slot == 0 {
                let mut first = [0; 2 * FRAME_BYTES];
                let paired = matches!(file.read_at(&mut first, 0), Ok(n) if n == first.len());
                let (header, bytes) = first.split_at_mut(FRAME_BYTES);
                if !paired {
                    // Retry the exact sectors on the same pinned inode. A
                    // failed pair supplies no bytes to either check.
                    self.read_header(p, &file, header)?;
                }
                let count = self.check_header(p, header, len)?;
                self.opened = Some(CheckedPack {
                    pin: &p.pin,
                    id: p.id,
                    file,
                    count,
                });
                if !paired {
                    let opened = self.opened.as_ref().unwrap();
                    opened.file.read_exact_at(bytes, BLOCK)?;
                }
                // A checked header does not authenticate even the adjacent frame.
                return Ok(consume(verify(&p.frame, bytes)?));
            }
            let mut header = [0; FRAME_BYTES];
            self.read_header(p, &file, &mut header)?;
            let count = self.check_header(p, &header, len)?;
            self.opened = Some(CheckedPack {
                pin: &p.pin,
                id: p.id,
                file,
                count,
            });
        }
        let opened = self.opened.as_ref().unwrap();
        if p.slot >= opened.count {
            return Err(Error::InvalidPack);
        }
        if let Some(at) = p.slot.checked_sub(self.span_start) {
            let at = at as usize * FRAME_BYTES;
            if let Some(bytes) = self.span.get(at..at + FRAME_BYTES) {
                return Ok(consume(verify(&p.frame, bytes)?));
            }
        }
        let width = if self.span_failed { 1 } else { width().min(PACK_READ_SPAN) };
        if width > 1 && width <= opened.count - p.slot {
            let size = width as usize * FRAME_BYTES;
            self.span.resize(size, 0);
            let at = (u64::from(p.slot) + 1) * BLOCK;
            if matches!(opened.file.read_at(&mut self.span, at), Ok(n) if n == size) {
                self.span_start = p.slot;
                let bytes = &self.span[..FRAME_BYTES];
                return Ok(consume(verify(&p.frame, bytes)?));
            }
            // Treat a short or failed span only as an optimization miss.
            // Retry each requested sector independently; do not keep partial bytes.
            self.span.clear();
            self.span_failed = true;
        }
        let bytes = PackDirectory::raw(&opened.file, opened.count, p)?;
        Ok(consume(payload(&p.frame, &bytes)))
    }
}

fn payload<'a>(frame: &FrameRef, bytes: &'a [u8]) -> &'a [u8] {
    &bytes[tidefs_canonical_frame::HEADER_BYTES..][..frame.payload_len as usize]
}

impl PackDirectory {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let dir = Self::lock_directory(path, true)?;
        #[cfg(target_os = "linux")]
        if quota_owner(&dir)?.is_some() {
            return Err(quota_owner_mismatch());
        }
        Ok(Self::from_locked(dir))
    }

    fn from_locked(dir: File) -> Self {
        Self {
            dir,
            pending: Arc::default(),
            reaper: Mutex::new(()),
            pid: std::process::id(),
            custody: None,
            #[cfg(target_os = "linux")]
            node_custody: None,
            #[cfg(target_os = "linux")]
            quota: None,
            #[cfg(target_os = "linux")]
            quota_ceilings: None,
            #[cfg(target_os = "linux")]
            inode_ceilings: None,
            #[cfg(target_os = "linux")]
            quota_owner: None,
        }
    }

    /// Limit logical bytes of packs held by this directory session, including
    /// staging, installed pins and retirement. This does not set a disk quota.
    #[must_use]
    pub fn with_custody_limit(mut self, bytes: u64) -> Self {
        self.custody = Some(Arc::new(custody::Budget::new(bytes)));
        self
    }

    pub(crate) fn peak_custody_bytes(&self) -> u64 {
        self.custody.as_ref().map_or(0, |budget| budget.peak())
    }

    /// Join the configured node pack custody limit before opening the member.
    /// A missing policy leaves the attachment limit in force unless required.
    #[cfg(target_os = "linux")]
    pub fn with_host_custody(mut self, required: bool) -> Result<Self, Error> {
        let budget = node_custody::Budget::open()?;
        if required && !budget.configured() {
            return Err(io::Error::new(io::ErrorKind::NotFound,
                "auxiliary pack node custody policy required").into());
        }
        self.node_custody = Some(budget);
        Ok(self)
    }

    pub(crate) fn has_node_custody(&self) -> bool {
        #[cfg(target_os = "linux")]
        { self.node_custody.as_ref().is_some_and(node_custody::Budget::configured) }
        #[cfg(not(target_os = "linux"))]
        { false }
    }

    /// Check the marked owner, quota IDs and optional ceilings on the same
    /// locked directory FD used for all subsequent pack allocations.
    #[cfg(target_os = "linux")]
    pub fn open_for_volume(
        path: &Path,
        pool: [u8; 16],
        volume: [u8; 16],
        identity: Option<PackQuotaIdentity>,
        ceilings: Option<PackQuotaCeilings>,
        inode_ceilings: Option<PackQuotaCeilings>,
        require_owner: bool,
    ) -> Result<Self, Error> {
        Self::from_quota_directory(Self::lock_directory(path, true)?, pool, volume,
            identity, ceilings, inode_ceilings, require_owner)
    }

    #[cfg(target_os = "linux")]
    fn from_quota_directory(
        dir: File, pool: [u8; 16], volume: [u8; 16], identity: Option<PackQuotaIdentity>,
        ceilings: Option<PackQuotaCeilings>, inode_ceilings: Option<PackQuotaCeilings>, require_owner: bool,
    ) -> Result<Self, Error> {
        let marker = quota_owner(&dir)?;
        if inode_ceilings.is_some() && ceilings.is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,
                "auxiliary pack inode ceilings require block ceilings").into());
        }
        match &marker {
            Some(marker) => {
                let expected = identity.ok_or_else(quota_owner_mismatch)?;
                if marker.bytes() != quota_owner_value(pool, volume, expected).as_bytes() {
                    return Err(quota_owner_mismatch());
                }
            }
            None if require_owner => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                    "auxiliary pack quota owner marker required").into());
            }
            None => (),
        }
        let mut store = Self::from_locked(dir);
        store.quota = identity;
        store.quota_ceilings = ceilings;
        store.inode_ceilings = inode_ceilings;
        store.quota_owner = marker;
        store.check_quota_limits()?;
        Ok(store)
    }

    /// Reserve an anonymous cache extent on the pinned backing admitted by
    /// the caller. No name or receipt is published. Writes may only overwrite
    /// the preallocated extent. Provisioning must not change while it is in use.
    #[cfg(target_os = "linux")]
    pub fn reserve_disposable_frames(
        dir: File, pool: [u8; 16], volume: [u8; 16], identity: PackQuotaIdentity,
        ceilings: PackQuotaCeilings, bytes: u64,
    ) -> Result<DisposableFrames, Error> {
        if bytes == 0 || bytes % BLOCK != 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
        }
        let meta = dir.metadata()?;
        if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        }
        import::local_backing(&dir)?;
        import::lock(&dir, true)?;
        let custody = Self::from_quota_directory(dir, pool, volume, Some(identity), Some(ceilings), None, true)?;
        let budget = node_custody::Budget::open()?;
        if !budget.configured() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "auxiliary pack node custody policy required").into());
        }
        let pages = budget.reserve(bytes)?;
        std::thread::Builder::new().name("tidefs-cache-reserve".into()).spawn(move || {
            respect_local_quota().map_err(io::Error::from)?;
            custody.check_directory_quota()?;
            let file = File::from(openat(&custody.dir, ".", OFlags::CLOEXEC | OFlags::TMPFILE |
                OFlags::EXCL | OFlags::DIRECT | OFlags::RDWR, Mode::RUSR | Mode::WUSR).map_err(io::Error::from)?);
            identity.check(&file, false)?;
            rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, bytes).map_err(io::Error::from)?;
            custody.check_directory_quota()?;
            identity.check(&file, false)?;
            Ok(DisposableFrames { file, _pages: pages, _directory: custody })
        })?.join().map_err(|_| io::Error::other("disposable cache reservation thread stopped"))?
    }

    #[cfg(target_os = "linux")]
    pub(super) fn check_directory_quota(&self) -> Result<(), Error> {
        self.check_directory_owner()?;
        self.check_quota_limits()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn check_receipt_quota(&self, places: &[PackedFrame]) -> Result<(), Error> {
        self.check_directory_quota()?;
        if let Some(expected) = self.quota {
            // A receipt covers one pack. Check the charged inode through
            // its existing pin, not the name or the directory's inheritance.
            let first = places.first().ok_or(Error::InvalidPack)?;
            self.check_pinned_charge(expected, first)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn check_placement_charges<'a>(
        &self,
        rows: impl Iterator<Item = &'a PackedFrame>,
        check_running: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if let Some(expected) = self.quota {
            // Only complete receipts enter the plan. Their first rows pin
            // every inode, including packs reused from the preceding cut.
            for first in rows.filter(|row| row.slot() == 0) {
                check_running()?;
                self.check_pinned_charge(expected, first)?;
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn check_pinned_charge(&self, expected: PackQuotaIdentity, row: &PackedFrame) -> Result<(), Error> {
        if !self.owns_pin(&row.pin) {
            return Err(Error::WriterFenced);
        }
        expected.check(row.pin.file(), false)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn check_directory_owner(&self) -> Result<(), Error> {
        // Every worker pins the marker state it admitted, even when it
        // requested no quota IDs. A new owner requires fresh admission.
        let current = quota_owner(&self.dir)?;
        if current.as_ref().map(QuotaOwnerMarker::bytes)
            != self.quota_owner.as_ref().map(QuotaOwnerMarker::bytes)
        {
            return Err(quota_owner_mismatch());
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn check_quota_limits(&self) -> Result<(), Error> {
        if let Some(expected) = self.quota {
            expected.check(&self.dir, true)?;
        }
        if let Some(ceilings) = self.quota_ceilings {
            let expected = self.quota.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput,
                "auxiliary pack hard ceilings require a quota identity"))?;
            let (project, group) = tidefs_linux_fsverity::quota::hard_limits(
                &self.dir, expected.project.get(), expected.group.get(), self.inode_ceilings.is_some(),
            ).map_err(|e| io::Error::other(format!("cannot verify auxiliary pack hard quotas: {e}")))?;
            if project.blocks_kib > ceilings.project.get() || group.blocks_kib > ceilings.group.get() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!(
                    "auxiliary pack hard quotas exceed declared ceilings: project {}/{} KiB, group {}/{} KiB",
                    project.blocks_kib, ceilings.project, group.blocks_kib, ceilings.group,
                )).into());
            }
            if let Some(ceilings) = self.inode_ceilings {
                let (Some(project), Some(group)) = (project.inodes, group.inodes) else {
                    return Err(io::Error::other("cannot verify both auxiliary pack hard inode limits").into());
                };
                if project > ceilings.project.get() || group > ceilings.group.get() {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!(
                        "auxiliary pack hard inode quotas exceed declared ceilings: project {project}/{}, group {group}/{}",
                        ceilings.project, ceilings.group,
                    )).into());
                }
            }
        }
        Ok(())
    }

    pub(super) fn lock_directory(path: &Path, exclusive: bool) -> Result<File, Error> {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        import::local_backing(&f)?;
        let meta = f.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pack directory must be owned by this user and not writable by group or others",
            )
            .into());
        }
        import::lock(&f, exclusive)?;
        Ok(f)
    }
    fn object(&self, id: PackId, flags: OFlags) -> Result<File, Error> {
        let fd = openat(
            &self.dir,
            id.name(),
            flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }
    pub(crate) fn seal(
        &self,
        pool: [u8; 16],
        frames: &[(FrameRef, [u8; FRAME_BYTES])],
        target: PackTarget,
    ) -> Result<Vec<PackedFrame>, Error> {
        if self.pid != std::process::id() {
            return Err(Error::WriterFenced);
        }
        if frames.is_empty() || frames.len() > target.frames() {
            return Err(Error::InvalidPackTarget);
        }
        let count = frames.len() as u32;
        let bytes = (u64::from(count) + 1) * BLOCK;
        // Declare the lease before opening any FD. Before linking, unwind
        // closes all staging FDs before returning these bytes.
        let charge = custody::Lease {
            _attachment: self.custody.as_ref().map(|budget| budget.reserve(bytes)).transpose()?,
            #[cfg(target_os = "linux")]
            _node: self.node_custody.as_ref().map(|budget| budget.reserve(bytes)).transpose()?,
        };
        let mut nonce = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let h = crate::pack_header::encode(pool, nonce, frames)?;
        let id = PackId(*blake3::hash(&h).as_bytes());
        #[cfg(target_os = "linux")]
        self.check_directory_quota()?;
        // On Linux an interrupted prepare must not leave a named partial
        // object that no subsequent directory session can safely retire.
        #[cfg(target_os = "linux")]
        let f = File::from(
            openat(
                &self.dir,
                ".",
                OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )
            .map_err(|e| match e {
                rustix::io::Errno::ROFS => Error::ReadOnlyPackCreate(e.into()),
                _ => prepare_error(e.into()),
            })?,
        );
        #[cfg(not(target_os = "linux"))]
        let f = self.object(id, OFlags::CREATE | OFlags::EXCL | OFlags::RDWR)?;
        #[cfg(target_os = "linux")]
        if let Some(expected) = self.quota {
            expected.check(&f, false)?;
        }
        let meta = f.metadata()?;
        let identity = (meta.dev(), meta.ino());
        enum Part {
            Body,
            Header,
            Sync,
            Link,
        }
        #[cfg(target_os = "linux")]
        let mut custody = None;
        for part in include!("pack_prepare_order.in") {
            match part {
                Part::Body => {
                    for (i, (_, b)) in frames.iter().enumerate() {
                        f.write_all_at(b, (i as u64 + 1) * BLOCK)
                            .map_err(stage_io_error)?;
                    }
                }
                Part::Header => f.write_all_at(&h, 0).map_err(stage_io_error)?,
                Part::Sync => f.sync_all().map_err(stage_io_error)?,
                Part::Link => {
                    #[cfg(target_os = "linux")]
                    {
                        use rustix::fs::{linkat, AtFlags, CWD};
                        self.check_directory_quota()?;
                        if let Some(expected) = self.quota {
                            expected.check(&f, false)?;
                        }
                        use std::os::fd::AsRawFd;
                        // Open the same inode read-only before linking. If this
                        // fails, no name needs cleanup. The writable stage never
                        // outlives sealing, so it cannot block a later remount.
                        let source = format!("/proc/self/fd/{}", f.as_raw_fd());
                        custody = Some(File::open(&source)?);
                        // Publish without replacing a name. The proc fd bridge
                        // works without CAP_DAC_READ_SEARCH.
                        if let Err(cause) = linkat(
                            CWD,
                            source,
                            &self.dir,
                            id.name(),
                            AtFlags::SYMLINK_FOLLOW,
                        ) {
                            let error = io::Error::from(cause);
                            // Directory growth can be refused after the file
                            // itself fits. Do not retry if custody is uncertain.
                            if is_capacity_error(&error) && f.metadata().is_ok_and(|m| m.nlink() == 0) {
                                return Err(Error::AnonymousPackCapacity(error));
                            }
                            return Err(error.into());
                        }
                    }
                }
            }
        }
        // The name is now ours, even if directory sync or readback fails.
        // Keep the create-time inode for exact retirement before any more
        // fallible operations. This is custody, not a verified receipt.
        #[cfg(target_os = "linux")]
        let f = {
            drop(f);
            custody.expect("linked auxiliary pack has read-only custody")
        };
        let pin = self.pin(id, f, bytes, identity, charge);
        self.dir.sync_all().map_err(Error::LinkedPackSync)?;
        // Reopen the object by its final identity. A successful write is not a
        // verified copy. No receipt is returned on partial or uncertain I/O.
        let (f, actual) = self.checked(id, &pin).map_err(linked_readback_error)?;
        if count != actual {
            return Err(Error::InvalidPack);
        }
        let mut receipts = Vec::with_capacity(frames.len());
        let mut observed = blake3::Hasher::new();
        for (index, (expected, _)) in frames.iter().enumerate() {
            let slot = index as u32;
            let place = PackedFrame {
                pin: pin.clone(),
                id,
                slot,
                frame: *expected,
            };
            let b = Self::raw(&f, count, &place).map_err(linked_readback_error)?;
            observed.update(&b);
            receipts.push(place);
        }
        if observed.finalize().as_bytes() != &h[48..80] {
            return Err(Error::InvalidPack);
        }
        Ok(receipts)
    }
    pub(crate) fn mirror(
        &self,
        remote: &crate::S3Mirror,
        places: &[PackedFrame],
        check: &dyn Fn() -> Result<(), Error>,
    ) -> Result<u64, Error> {
        let first = places.first().ok_or(Error::InvalidPack)?;
        let (f, count) = self.checked(first.id, &first.pin)?;
        if count as usize != places.len() {
            return Err(Error::InvalidPack);
        }
        let len = (1 + places.len()) * FRAME_BYTES;
        let mut expected = vec![0; len];
        f.read_exact_at(&mut expected, 0)?;
        if blake3::hash(&expected[..FRAME_BYTES]).as_bytes() != &first.id.0 {
            return Err(Error::InvalidPack);
        }
        for (i, p) in places.iter().enumerate() {
            if !Arc::ptr_eq(&p.pin, &first.pin) || p.id != first.id || p.slot as usize != i {
                return Err(Error::InvalidPack);
            }
            verify(
                &p.frame,
                &expected[(i + 1) * FRAME_BYTES..(i + 2) * FRAME_BYTES],
            )?;
        }
        // A cursor or retry can outlive the local quota contract that admitted
        // this receipt. Recheck the exact charge before starting any request.
        check()?;
        #[cfg(target_os = "linux")]
        self.check_receipt_quota(places)?;
        remote.mirror(first.id, &expected, check)?;
        Ok(len as u64)
    }
    fn open_pinned(&self, id: PackId, pin: &PackPin, wrong_inode: impl FnOnce()) -> Result<(File, u64), Error> {
        if !self.owns_pin(pin) {
            return Err(Error::WriterFenced);
        }
        let f = self.object(id, OFlags::RDONLY)?;
        let meta = f.metadata()?;
        if !meta.is_file() {
            return Err(Error::NotRegularFile);
        }
        if !pin.same_inode(&meta) {
            wrong_inode();
            return Err(Error::InvalidPack);
        }
        Ok((f, meta.len()))
    }
    fn checked(&self, id: PackId, pin: &PackPin) -> Result<(File, u32), Error> {
        let (f, len) = self.open_pinned(id, pin, || {})?;
        let mut h = [0; FRAME_BYTES];
        f.read_exact_at(&mut h, 0)?;
        Ok((f, Self::check_header(&h, len, id)?))
    }
    fn check_header(h: &[u8], len: u64, id: PackId) -> Result<u32, Error> {
        if blake3::hash(h).as_bytes() != &id.0 {
            return Err(Error::InvalidPack);
        }
        let target = PackTarget::from_bytes(len)?;
        crate::pack_header::count(h, len, target.frames())
            .map(|count| count as u32)
            .ok_or(Error::InvalidPack)
    }
    fn raw(f: &File, count: u32, p: &PackedFrame) -> Result<[u8; FRAME_BYTES], Error> {
        if p.slot >= count {
            return Err(Error::InvalidPack);
        }
        let mut b = [0; FRAME_BYTES];
        f.read_exact_at(&mut b, (u64::from(p.slot) + 1) * BLOCK)?;
        verify(&p.frame, &b)?;
        Ok(b)
    }
    pub(crate) fn read_raw(&self, p: &PackedFrame) -> Result<[u8; FRAME_BYTES], Error> {
        let (f, count) = self.checked(p.id, &p.pin)?;
        Self::raw(&f, count, p)
    }
    pub(super) fn verify_complete(&self, places: &[PackedFrame]) -> Result<(), Error> {
        let first = places.first().ok_or(Error::InvalidPack)?;
        let (file, count) = self.checked(first.id, &first.pin)?;
        if first.slot != 0 || count as usize != places.len() {
            return Err(Error::InvalidPack);
        }
        for (i, p) in places.iter().enumerate() {
            if !first.adjacent_at(p, i as u32) {
                return Err(Error::InvalidPack);
            }
            Self::raw(&file, count, p)?;
        }
        Ok(())
    }
    pub(super) fn reader(&self) -> PackRead<'_> {
        PackRead {
            dir: self,
            opened: None,
            rejected_pack: None,
            missing_pack: None,
            span: Vec::new(),
            span_start: 0,
            span_failed: false,
        }
    }
    pub fn read(&self, p: &PackedFrame) -> Result<Vec<u8>, Error> {
        let b = self.read_raw(p)?;
        Ok(payload(&p.frame, &b).to_vec())
    }
}
