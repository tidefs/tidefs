// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Non-evicting local pack store. Pathnames are not indexes: only a trusted
//! pack receipt and independently expected frame reference authorize a read.
use super::{import, Error, FrameRef, BLOCK, FRAME_BYTES};
use rustix::fs::{openat, Mode, OFlags};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
};
use tidefs_canonical_frame::verify;

#[path = "pack_retire.rs"]
mod retire;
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
}
/// Keep one verified pack header and descriptor for the current range.
/// The receipt pin remains live until the descriptor is dropped.
pub(super) struct PackRead<'a> {
    dir: &'a PackDirectory,
    opened: Option<CheckedPack<'a>>,
    span: Option<PackSpan>,
}
const SPAN_FRAMES: usize = 8;
struct PackSpan {
    bytes: Box<[u8; SPAN_FRAMES * FRAME_BYTES]>,
    start: u32,
    count: u32,
}
struct CheckedPack<'a> {
    pin: &'a PackPin,
    id: PackId,
    file: File,
    count: u32,
}
impl<'a> PackRead<'a> {
    pub(super) fn read(&mut self, p: &'a PackedFrame) -> Result<Vec<u8>, Error> {
        self.read_ahead(p, |_| None)
    }

    pub(super) fn read_ahead(
        &mut self,
        p: &'a PackedFrame,
        next: impl Fn(u64) -> Option<&'a PackedFrame>,
    ) -> Result<Vec<u8>, Error> {
        if self
            .opened
            .as_ref()
            .is_none_or(|o| !std::ptr::eq(o.pin, Arc::as_ref(&p.pin)) || o.id != p.id)
        {
            self.opened = None;
            if let Some(span) = &mut self.span {
                span.count = 0;
            }
            if !self.dir.owns_pin(&p.pin) {
                return Err(Error::WriterFenced);
            }
            let (file, count) = self.dir.checked(p.id)?;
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
        if let Some(span) = &self.span {
            if let Some(index) = p.slot.checked_sub(span.start).filter(|i| *i < span.count) {
                let at = index as usize * FRAME_BYTES;
                return Ok(verify(&p.frame, &span.bytes[at..at + FRAME_BYTES])?.to_vec());
            }
        }
        let count = (1..SPAN_FRAMES as u32)
            .take_while(|&i| {
                p.slot + i < opened.count
                    && next(u64::from(i)).is_some_and(|following| {
                        std::ptr::eq(opened.pin, Arc::as_ref(&following.pin))
                            && following.id == p.id
                            && following.slot == p.slot + i
                    })
            })
            .count()
            + 1;
        if count > 1 {
            let span = self.span.get_or_insert_with(|| PackSpan {
                bytes: Box::new([0; SPAN_FRAMES * FRAME_BYTES]),
                start: 0,
                count: 0,
            });
            span.count = 0;
            if opened
                .file
                .read_exact_at(
                    &mut span.bytes[..count * FRAME_BYTES],
                    (u64::from(p.slot) + 1) * BLOCK,
                )
                .is_ok()
            {
                span.start = p.slot;
                span.count = count as u32;
                return Ok(verify(&p.frame, &span.bytes[..FRAME_BYTES])?.to_vec());
            }
            // A failed span doesn't identify the failed slot. Retry the
            // current row alone so later faults cannot change its routing.
        }
        let bytes = PackDirectory::raw(&opened.file, opened.count, p)?;
        Ok(bytes[tidefs_canonical_frame::HEADER_BYTES..][..p.frame.payload_len as usize].to_vec())
    }
}
impl PackDirectory {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let f = Self::lock_directory(path, true)?;
        Ok(Self {
            dir: f,
            pending: Arc::default(),
            reaper: Mutex::new(()),
            pid: std::process::id(),
        })
    }
    pub(super) fn lock_directory(path: &Path, exclusive: bool) -> Result<File, Error> {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        import::local_backing(&f)?;
        use std::os::unix::fs::MetadataExt;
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
        let f = File::from(fd);
        if !f.metadata()?.is_file() {
            return Err(Error::NotRegularFile);
        }
        Ok(f)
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
        let mut nonce = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let h = crate::pack_header::encode(pool, nonce, frames)?;
        let id = PackId(*blake3::hash(&h).as_bytes());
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
            .map_err(io::Error::from)?,
        );
        #[cfg(not(target_os = "linux"))]
        let f = self.object(id, OFlags::CREATE | OFlags::EXCL | OFlags::RDWR)?;
        enum Part {
            Body,
            Header,
            Sync,
            Link,
        }
        for part in include!("pack_prepare_order.in") {
            match part {
                Part::Body => {
                    for (i, (_, b)) in frames.iter().enumerate() {
                        f.write_all_at(b, (i as u64 + 1) * BLOCK)?;
                    }
                }
                Part::Header => f.write_all_at(&h, 0)?,
                Part::Sync => f.sync_all()?,
                Part::Link => {
                    #[cfg(target_os = "linux")]
                    {
                        use rustix::fs::{linkat, AtFlags, CWD};
                        use std::os::fd::AsRawFd;
                        // Publish without replacing a name. The proc fd bridge
                        // works without CAP_DAC_READ_SEARCH.
                        linkat(
                            CWD,
                            format!("/proc/self/fd/{}", f.as_raw_fd()),
                            &self.dir,
                            id.name(),
                            AtFlags::SYMLINK_FOLLOW,
                        )
                        .map_err(io::Error::from)?;
                    }
                }
            }
        }
        self.dir.sync_all()?;
        let original = f;
        // Reopen the object by its final identity. A successful write is not a
        // verified copy. No receipt is returned on partial or uncertain I/O.
        let (f, actual) = self.checked(id)?;
        if count != actual {
            return Err(Error::InvalidPack);
        }
        use std::os::unix::fs::MetadataExt;
        let a = original.metadata()?;
        let b = f.metadata()?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(Error::InvalidPack);
        }
        let pin = self.pin(id, original, (u64::from(count) + 1) * BLOCK);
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
            let b = Self::raw(&f, count, &place)?;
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
    ) -> Result<u64, Error> {
        let first = places.first().ok_or(Error::InvalidPack)?;
        let (f, count) = self.checked(first.id)?;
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
            if !self.owns_pin(&p.pin) || p.id != first.id || p.slot as usize != i {
                return Err(Error::InvalidPack);
            }
            verify(
                &p.frame,
                &expected[(i + 1) * FRAME_BYTES..(i + 2) * FRAME_BYTES],
            )?;
        }
        remote.mirror(first.id, f, &expected)?;
        Ok(len as u64)
    }
    fn checked(&self, id: PackId) -> Result<(File, u32), Error> {
        let f = self.object(id, OFlags::RDONLY)?;
        let mut h = [0; FRAME_BYTES];
        f.read_exact_at(&mut h, 0)?;
        if blake3::hash(&h).as_bytes() != &id.0 {
            return Err(Error::InvalidPack);
        }
        let len = f.metadata()?.len();
        let target = PackTarget::from_bytes(len)?;
        let count =
            crate::pack_header::count(&h, len, target.frames()).ok_or(Error::InvalidPack)? as u32;
        Ok((f, count))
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
        if !self.owns_pin(&p.pin) {
            return Err(Error::WriterFenced);
        }
        let (f, count) = self.checked(p.id)?;
        Self::raw(&f, count, p)
    }
    pub(super) fn reader(&self) -> PackRead<'_> {
        PackRead {
            dir: self,
            opened: None,
            span: None,
        }
    }
    pub fn read(&self, p: &PackedFrame) -> Result<Vec<u8>, Error> {
        let b = self.read_raw(p)?;
        Ok(b[tidefs_canonical_frame::HEADER_BYTES..][..p.frame.payload_len as usize].to_vec())
    }
}
