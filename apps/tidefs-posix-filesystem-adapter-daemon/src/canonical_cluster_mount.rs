// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Canonical quorum attachment. No local member is opened and file I/O is direct.
use super::HandoffSignals;
use fuser::{
    FileAttr, Filesystem, MountOption, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request,
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    num::NonZeroU64 as Nz,
    os::fd::{AsFd, BorrowedFd},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
    sync::Arc,
    time::Duration,
};
use tidefs_cache_core::PeerReadReservation;
use tidefs_canonical_frame::namespace_wire::{valid_name, MAX_NAME_BYTES};
use tidefs_local_member::{DirectoryEntries, NamedFile};
use tidefs_pool_log::write_rpc::{FilesystemQueue, FilesystemResult, FilesystemSyncError};
use tidefs_types_vfs_core::{PosixAttrs, ROOT_INODE_ID};
use tokio::io::unix::AsyncFd;
const ROOT: u64 = ROOT_INODE_ID.get();
const TTL: Duration = Duration::ZERO;

fn file_inode(node: u64) -> Option<Nz> {
    Nz::new(node).filter(|n| n.get() != ROOT)
}

fn routed_failure(mut line: String, route: Option<(u64, io::ErrorKind)>) -> String {
    if let Some((slot, kind)) = route {
        use std::fmt::Write;
        let _ = write!(line, "; first failed route: voter {slot} ({kind:?})");
    }
    line
}

fn observe_until_stop<T>(
    runtime: &tokio::runtime::Runtime,
    stop: Option<&AsyncFd<BorrowedFd<'_>>>,
    observation: impl std::future::Future<Output = io::Result<T>>,
) -> io::Result<Option<T>> {
    // Leave the stop signal readable so the loop won't dispatch again.
    // Only use this with observations that cannot resolve or submit edits.
    if let Some(stop) = stop {
        runtime.block_on(async {
            tokio::select! {
                biased;
                ready = stop.readable() => ready.map(|_| None),
                result = observation => result.map(Some),
            }
        })
    } else {
        runtime.block_on(observation).map(Some)
    }
}

struct Adapter<'q, 'h> {
    queue: &'q mut FilesystemQueue<'h>,
    report: &'q mut QuorumMountReport,
    runtime: &'q tokio::runtime::Runtime,
    stop: Option<&'q AsyncFd<BorrowedFd<'q>>>,
    owner: (u32, u32),
    handles: BTreeMap<u64, (u64, i32)>,
    // None is a live sync-only handle. It never acquires a capture.
    directories: DirectoryCaptures,
    last: u64,
    atomic_trunc: bool,
    card_unmounted: bool,
}

// A sync-only handle keeps no listing and needs no node RAM cell. Authenticated
// listings share storage, not read authority, until the last reference closes.
#[derive(Default)]
struct DirectoryCaptures {
    handles: BTreeMap<u64, Option<Arc<DirectoryEntries>>>,
    charge: usize,
    reservation: Option<PeerReadReservation>,
}

type PreparedCapture = (Arc<DirectoryEntries>, usize, Option<PeerReadReservation>);

impl DirectoryCaptures {
    fn weight(rows: &DirectoryEntries) -> usize {
        std::mem::size_of::<DirectoryEntries>() + 2 * std::mem::size_of::<usize>()
            + rows.capacity() * std::mem::size_of::<(Vec<u8>, Nz)>()
            + rows.iter().map(|(name, _)| name.capacity()).sum::<usize>()
    }

    fn prepare(
        &self, rows: DirectoryEntries, (pool, dataset): ([u8; 16], [u8; 16]),
    ) -> Result<PreparedCapture, i32> {
        if let Some(prior) = self.handles.values().rev().flatten().find(|prior| prior.as_ref() == &rows) {
            return Ok((Arc::clone(prior), 0, None));
        }
        let pending = self.reservation.is_none().then(|| PeerReadReservation::on_host(pool, dataset));
        let reservation = self.reservation.as_ref().or(pending.as_ref()).expect("capture reservation");
        let weight = Self::weight(&rows);
        if !reservation.permits_retention()
            || (reservation.status() == "reserved" && weight > PeerReadReservation::RESIDENT_BYTES - self.charge)
        {
            return Err(libc::ENOMEM);
        }
        Ok((Arc::new(rows), weight, pending))
    }

    fn insert(&mut self, fh: u64, capture: Option<PreparedCapture>) {
        let rows = capture.map(|(rows, weight, pending)| {
            if pending.is_some() {
                self.reservation = pending;
            }
            self.charge += weight;
            rows
        });
        let replaced = self.handles.insert(fh, rows);
        debug_assert!(replaced.is_none());
    }

    fn remove(&mut self, fh: u64) -> bool {
        let Some(rows) = self.handles.remove(&fh) else { return false; };
        if let Some(rows) = rows {
            if Arc::strong_count(&rows) == 1 {
                self.charge -= Self::weight(&rows);
            }
            drop(rows);
            if self.charge == 0 {
                self.reservation = None;
            }
        }
        true
    }
}

impl<'q, 'h> Adapter<'q, 'h> {
    fn new(
        queue: &'q mut FilesystemQueue<'h>,
        runtime: &'q tokio::runtime::Runtime,
        report: &'q mut QuorumMountReport,
        owner: (u32, u32),
        stop: Option<&'q AsyncFd<BorrowedFd<'q>>>,
    ) -> Self {
        Self {
            queue,
            runtime,
            report,
            stop,
            owner,
            handles: BTreeMap::new(),
            directories: DirectoryCaptures::default(),
            last: 0,
            atomic_trunc: false,
            card_unmounted: false,
        }
    }

    fn lookup_file(&mut self, name: &OsStr) -> Result<Option<NamedFile>, i32> {
        if name.len() > MAX_NAME_BYTES {
            return Err(libc::ENAMETOOLONG);
        }
        match observe_until_stop(self.runtime, self.stop, self.queue.lookup(name.as_bytes()))
            .map_err(|error| {
                self.report.first_lookup_failure.get_or_insert_with(|| {
                    routed_failure(
                        format!("first lookup EIO during LOOKUP ({:?})", error.kind()),
                        self.queue.first_failed_route(),
                    )
                });
                libc::EIO
            })?
            .ok_or(libc::EINTR)?
        {
            FilesystemResult::File(file, _) => Ok(Some(file)),
            FilesystemResult::Absent => Ok(None),
            FilesystemResult::Directory(_) | FilesystemResult::RenameOperands(_) => Err(libc::EIO),
        }
    }
    fn read_file(
        &mut self,
        node: u64,
        offset: u64,
        size: u32,
    ) -> Result<(NamedFile, Vec<u8>), i32> {
        let inode = file_inode(node).ok_or(libc::ENOENT)?;
        let size = size.min(tidefs_canonical_frame::MAX_PAYLOAD as u32);
        let result = observe_until_stop(
            self.runtime,
            self.stop,
            self.queue.read_range(inode, offset, size),
        );
        match result
            .map_err(|error| {
                self.report.first_read_failure.get_or_insert_with(|| {
                    let (stage, route) = if self.queue.pending() {
                        ("pending edit", None)
                    } else {
                        ("range observation", self.queue.first_failed_route())
                    };
                    routed_failure(
                        format!("first read EIO during READ ({stage}: {:?})", error.kind()),
                        route,
                    )
                });
                libc::EIO
            })?
            .ok_or(libc::EINTR)?
        {
            FilesystemResult::File(file, bytes) => Ok((file, bytes)),
            FilesystemResult::Absent => Err(libc::ENOENT),
            FilesystemResult::Directory(_) | FilesystemResult::RenameOperands(_) => Err(libc::EIO),
        }
    }
    fn confirmed_inode(&mut self, node: u64, operation: &str) -> Result<NamedFile, i32> {
        let inode = file_inode(node).ok_or(libc::ENOENT)?;
        observe_until_stop(self.runtime, self.stop, self.queue.mounted_inode(inode))
            .map_err(|error| {
                self.report.first_inode_failure.get_or_insert_with(|| {
                    routed_failure(
                        format!(
                            "first inode observation EIO during {operation} ({:?})",
                            error.kind()
                        ),
                        self.queue.first_failed_route(),
                    )
                });
                libc::EIO
            })?
            .ok_or(libc::EINTR)?
            .ok_or(libc::ENOENT)
    }
    fn file_attr(&self, file: NamedFile) -> FileAttr {
        super::canonical_mount::file_attr(
            file.inode.get(),
            PosixAttrs::canonical_file(self.owner, true, file.size, file.links),
        )
    }
    fn remember_directory_failure(&mut self, operation: &str, error: io::ErrorKind) {
        // Keep only the first failure. The CLI reports it after the session stops.
        self.report.first_directory_failure.get_or_insert_with(|| {
            routed_failure(
                format!("first directory observation EIO during {operation} ({error:?})"),
                self.queue.first_failed_route(),
            )
        });
    }
    // Never write to a potentially blocked log while serving the kernel.
    // Only the first error survives. Neither file operands nor arbitrary
    // peer error messages belong in the mount summary.
    fn remember_write_failure(&mut self, step: &str) {
        self.report.first_write_failure.get_or_insert_with(|| {
            mutation_failure(format!("first write EIO during {step}"), self.queue)
        });
    }

    fn remember_resize_failure(&mut self, operation: &str, step: &str, kind: io::ErrorKind) {
        self.report.first_resize_failure.get_or_insert_with(|| {
            mutation_failure(
                format!("first resize EIO during {operation} ({step}: {kind:?})"),
                self.queue,
            )
        });
    }

    fn remember_rename_failure(&mut self, step: &str, kind: io::ErrorKind) {
        self.report.first_rename_failure.get_or_insert_with(|| {
            mutation_failure(format!("first rename EIO during {step} ({kind:?})"), self.queue)
        });
    }

    fn permit_mutation(&self) -> Result<(), i32> {
        if self.report.writes_need_remount {
            Err(libc::EIO)
        } else {
            Ok(())
        }
    }
    fn resize_file(
        &mut self,
        node: u64,
        size: u64,
        operation: &str,
    ) -> Result<(NamedFile, bool), i32> {
        self.permit_mutation()?;
        if node == ROOT {
            return Err(libc::EISDIR);
        }
        if size > tidefs_canonical_frame::MAX_PAYLOAD as u64 {
            return Err(libc::EFBIG);
        }
        let inode = file_inode(node).ok_or(libc::ENOENT)?;
        let mut file = match observe_until_stop(self.runtime, self.stop, self.queue.inode_before_edit(inode)) {
            Ok(Some(Some(file))) => file,
            Ok(Some(None)) => return Err(libc::ENOENT),
            Ok(None) => return Err(libc::EINTR),
            Err(error) => {
                if !self.queue.pending() {
                    self.remember_resize_failure(
                        operation,
                        "inode check; edit not submitted",
                        error.kind(),
                    );
                }
                return Err(libc::EIO);
            }
        };
        // The fresh quorum read verified the inode and its contents. This
        // mount has no timestamp or mode change to commit at equal length.
        if u64::from(file.size) == size {
            return Ok((file, false));
        }
        if let Err(e) = self.runtime.block_on(self.queue.resize(file.inode, size)) {
            let pending = self.queue.pending();
            self.report.writes_need_remount |= pending;
            let kind = e.kind();
            let errno = mutation_errno(e);
            if errno == libc::EIO {
                let step = if pending {
                    "edit; outcome pending at failure"
                } else {
                    "edit; no pending request at failure"
                };
                self.remember_resize_failure(operation, step, kind);
            }
            return Err(errno);
        }
        file.size = size as u32;
        Ok((file, true))
    }
}

fn mutation_failure(mut line: String, queue: &FilesystemQueue) -> String {
    if let Some((slot, kind)) = queue.first_failed_route() {
        use std::fmt::Write;
        let _ = write!(line, "; first failed route: voter {slot}");
        if let Some(phase) = queue.first_failed_edit_phase() {
            let _ = write!(line, " during {phase}");
        }
        let _ = write!(line, " ({kind:?})");
    }
    line
}

fn mutation_errno(e: std::io::Error) -> i32 {
    if e.kind() == std::io::ErrorKind::StorageFull {
        libc::ENOSPC
    } else {
        libc::EIO
    }
}

impl Filesystem for Adapter<'_, '_> {
    fn init(&mut self, _: &Request<'_>, config: &mut fuser::KernelConfig) -> Result<(), i32> {
        if self.card_unmounted {
            if !self.handles.is_empty() || !self.directories.handles.is_empty() {
                return Err(libc::EIO);
            }
            // This observes the existing grant and refuses a pending edit.
            // It must not confirm an unknown edit or open a replacement grant.
            self.runtime
                .block_on(self.queue.check_mounted_view())
                .map_err(|_| libc::EIO)?;
            self.report.writes_need_remount = false;
            self.card_unmounted = false;
        }
        self.atomic_trunc = config
            .add_capabilities(fuser::consts::FUSE_ATOMIC_O_TRUNC)
            .is_ok();
        // Without this opt-in Linux can complete syncfs without asking the quorum.
        config.request_syncfs();
        Ok(())
    }
    fn destroy(&mut self) -> Result<(), i32> {
        // The native mount has its own stop descriptor and ends on DESTROY.
        self.card_unmounted = self.stop.is_none();
        Ok(())
    }
    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        if parent != ROOT {
            return reply.error(libc::ENOTDIR);
        }
        match self.lookup_file(name) {
            Ok(Some(file)) => reply.entry(&TTL, &self.file_attr(file), 0),
            Ok(None) => reply.error(libc::ENOENT),
            Err(e) => reply.error(e),
        }
    }
    fn getattr(&mut self, _: &Request<'_>, node: u64, reply: ReplyAttr) {
        let attr = if node == ROOT {
            // Linux checks root permissions before OPENDIR. Only the fixed
            // mount attributes are available on the way to a recovery sync.
            if !self.queue.pending() {
                match observe_until_stop(self.runtime, self.stop, self.queue.check_mounted_view()) {
                    Ok(Some(())) => (),
                    Ok(None) => return reply.error(libc::EINTR),
                    Err(error) => {
                        self.remember_directory_failure("root GETATTR", error.kind());
                        return reply.error(libc::EIO);
                    }
                }
            }
            Ok(super::canonical_mount::file_attr(
                ROOT,
                PosixAttrs::canonical_root(self.owner, true),
            ))
        } else {
            self.confirmed_inode(node, "GETATTR")
                .map(|file| self.file_attr(file))
        };
        match attr {
            Ok(a) => reply.attr(&TTL, &a),
            Err(e) => reply.error(e),
        }
    }
    fn setattr(
        &mut self,
        _: &Request<'_>,
        node: u64,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<fuser::TimeOrNow>,
        mtime: Option<fuser::TimeOrNow>,
        ctime: Option<std::time::SystemTime>,
        fh: Option<u64>,
        crtime: Option<std::time::SystemTime>,
        chgtime: Option<std::time::SystemTime>,
        bkuptime: Option<std::time::SystemTime>,
        flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        if !self.atomic_trunc
            || [mode, uid, gid, flags].iter().any(Option::is_some)
            || [atime, mtime].iter().any(Option::is_some)
            || [ctime, crtime, chgtime, bkuptime]
                .iter()
                .any(Option::is_some)
        {
            return reply.error(libc::EOPNOTSUPP);
        }
        let Some(size) = size else {
            return reply.error(libc::EOPNOTSUPP);
        };
        if let Some(fh) = fh {
            if !matches!(self.handles.get(&fh), Some(&(ino, access)) if ino == node && access != libc::O_RDONLY)
            {
                return reply.error(libc::EBADF);
            }
        }
        match self.resize_file(node, size, "SETATTR") {
            Ok((file, changed)) => {
                self.report.writes_need_remount |=
                    reply.try_attr(&TTL, &self.file_attr(file)).is_err() && changed;
            }
            Err(e) => reply.error(e),
        }
    }
    fn open(&mut self, _: &Request<'_>, node: u64, flags: i32, reply: ReplyOpen) {
        let mode = flags & libc::O_ACCMODE;
        if !matches!(mode, libc::O_RDONLY | libc::O_WRONLY | libc::O_RDWR)
            || flags & libc::O_APPEND != 0
            || (flags & libc::O_TRUNC != 0 && (!self.atomic_trunc || mode == libc::O_RDONLY))
        {
            return reply.error(libc::EOPNOTSUPP);
        }
        if node == ROOT {
            return reply.error(libc::EISDIR);
        }
        if self.handles.len() + self.directories.handles.len() >= 4096 {
            return reply.error(libc::EMFILE);
        }
        let Some(fh) = self.last.checked_add(1) else {
            return reply.error(libc::EMFILE);
        };
        let result = if flags & libc::O_TRUNC != 0 {
            self.resize_file(node, 0, "OPEN with O_TRUNC")
                .map(|(_, changed)| changed)
        } else {
            self.confirmed_inode(node, "OPEN").map(|_| false)
        };
        let changed = match result {
            Ok(changed) => changed,
            Err(e) => return reply.error(e),
        };
        self.last = fh;
        if reply.try_opened(fh, fuser::consts::FOPEN_DIRECT_IO).is_ok() {
            self.handles.insert(fh, (node, mode));
        } else {
            self.report.writes_need_remount |= changed;
        }
    }
    fn read(
        &mut self,
        _: &Request<'_>,
        node: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyData,
    ) {
        if !matches!(self.handles.get(&fh), Some(&(ino, mode)) if ino == node && mode != libc::O_WRONLY)
        {
            return reply.error(libc::EBADF);
        }
        let Ok(at) = u64::try_from(offset) else {
            return reply.error(libc::EINVAL);
        };
        match self.read_file(node, at, size) {
            Ok((_, bytes)) => reply.data(&bytes),
            Err(e) => reply.error(e),
        }
    }
    fn write(
        &mut self,
        _: &Request<'_>,
        node: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        write_flags: u32,
        flags: i32,
        _: Option<u64>,
        reply: ReplyWrite,
    ) {
        if !matches!(self.handles.get(&fh), Some(&(ino, mode)) if ino == node && mode != libc::O_RDONLY)
        {
            return reply.error(libc::EBADF);
        }
        if flags & libc::O_APPEND != 0 || write_flags & fuser::consts::FUSE_WRITE_CACHE != 0 {
            return reply.error(libc::EOPNOTSUPP);
        }
        if let Err(e) = self.permit_mutation() {
            return reply.error(e);
        }
        let Ok(at) = u64::try_from(offset) else {
            return reply.error(libc::EINVAL);
        };
        if data.is_empty() {
            return reply.written(0);
        }
        let Some(end) = at
            .checked_add(data.len() as u64)
            .filter(|&end| end <= tidefs_canonical_frame::MAX_PAYLOAD as u64)
        else {
            return reply.error(libc::EFBIG);
        };
        let Some(inode) = file_inode(node) else {
            return reply.error(libc::ENOENT);
        };
        // The inode check cannot submit an edit. Once overwrite starts,
        // let it finish so stop cannot discard an unconfirmed outcome.
        let size = match observe_until_stop(self.runtime, self.stop, self.queue.inode_before_edit(inode)) {
            Ok(Some(Some(file))) => file.size,
            Ok(Some(None)) => return reply.error(libc::ENOENT),
            Ok(None) => return reply.error(libc::EINTR),
            Err(_) => {
                // A previous unresolved request can also block this check.
                if !self.queue.pending() {
                    self.remember_write_failure("inode check; edit not submitted");
                }
                return reply.error(libc::EIO);
            }
        };
        let grew = end > u64::from(size);
        match self.runtime.block_on(self.queue.overwrite(inode, at, data)) {
            Ok(()) => {
                self.report.writes_need_remount |=
                    reply.try_written(data.len() as u32).is_err() && grew
            }
            Err(e) => {
                let pending = self.queue.pending();
                self.report.writes_need_remount |= grew && pending;
                let errno = mutation_errno(e);
                if errno == libc::EIO {
                    self.remember_write_failure(if pending {
                        "edit; outcome pending at failure"
                    } else {
                        "edit; no pending request at failure"
                    });
                }
                reply.error(errno);
            }
        }
    }
    fn release(
        &mut self,
        _: &Request<'_>,
        node: u64,
        fh: u64,
        _: i32,
        _: Option<u64>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        if self.handles.get(&fh).map(|p| p.0) != Some(node) {
            return reply.error(libc::EBADF);
        }
        self.handles.remove(&fh);
        reply.ok();
    }
    fn rename(
        &mut self,
        _: &Request<'_>,
        parent: u64,
        from: &OsStr,
        target_parent: u64,
        to: &OsStr,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        if parent != ROOT || target_parent != ROOT {
            return reply.error(libc::ENOTDIR);
        }
        if flags != 0 {
            return reply.error(libc::EOPNOTSUPP);
        }
        if let Err(e) = self.permit_mutation() {
            return reply.error(e);
        }
        let (from, to) = (from.as_bytes(), to.as_bytes());
        if from.len() > MAX_NAME_BYTES || to.len() > MAX_NAME_BYTES {
            return reply.error(libc::ENAMETOOLONG);
        }
        if valid_name(from).is_err() || valid_name(to).is_err() {
            return reply.error(libc::EINVAL);
        }
        if !self.queue.pending() {
            // Read both bindings from one verified root. The edit still
            // checks the exact predecessor at the voter.
            let [source, target] = match observe_until_stop(
                self.runtime,
                self.stop,
                self.queue.rename_operands(from, to),
            ) {
                Ok(Some(pair)) => pair,
                Ok(None) => return reply.error(libc::EINTR),
                Err(error) => {
                    self.remember_rename_failure("name check; edit not submitted", error.kind());
                    return reply.error(libc::EIO);
                }
            };
            let Some(source) = source else {
                return reply.error(libc::ENOENT);
            };
            // No distributed orphan pins yet: replacing a distinct inode
            // would unlink it while an open file description can still exist.
            match target {
                Some(inode) if inode == source => return reply.ok(),
                Some(_) => return reply.error(libc::EOPNOTSUPP),
                None => (),
            }
        }
        match self.runtime.block_on(self.queue.rename(from, to)) {
            Ok(()) => reply.ok(),
            Err(error) => {
                let kind = error.kind();
                let errno = mutation_errno(error);
                if errno == libc::EIO {
                    let step = if self.queue.pending() {
                        "edit; a request is pending"
                    } else {
                        "edit; no pending request at failure"
                    };
                    self.remember_rename_failure(step, kind);
                }
                reply.error(errno);
            }
        }
    }
    fn opendir(&mut self, _: &Request<'_>, node: u64, flags: i32, reply: ReplyOpen) {
        if node != ROOT {
            return reply.error(libc::ENOTDIR);
        }
        if flags & libc::O_ACCMODE != libc::O_RDONLY {
            return reply.error(libc::EISDIR);
        }
        // Each capture is at most one Names frame. Keep a separate small
        // limit on retained snapshots, not just the shared handle counter.
        if self.directories.handles.len() >= 64 || self.handles.len() + self.directories.handles.len() >= 4096 {
            return reply.error(libc::EMFILE);
        }
        let Some(fh) = self.last.checked_add(1) else {
            return reply.error(libc::EMFILE);
        };
        let capture = if self.queue.pending() {
            // A failed O_TRUNC can leave no descriptor to fsync. Opening
            // the root must neither retry the edit nor offer any names.
            None
        } else {
            match observe_until_stop(self.runtime, self.stop, self.queue.capture_directory()) {
                Ok(Some(rows)) => match self.directories.prepare(rows, self.queue.dataset_identity()) {
                    Ok(capture) => Some(capture),
                    Err(error) => return reply.error(error),
                },
                Ok(None) => return reply.error(libc::EINTR),
                Err(error) => {
                    self.remember_directory_failure("OPENDIR", error.kind());
                    return reply.error(libc::EIO);
                }
            }
        };
        self.last = fh;
        if reply.try_opened(fh, 0).is_ok() {
            self.directories.insert(fh, capture);
        }
    }
    fn readdir(&mut self, _: &Request<'_>, node: u64, fh: u64, offset: i64, reply: ReplyDirectory) {
        if node != ROOT || !self.directories.handles.contains_key(&fh) {
            return reply.error(libc::EBADF);
        }
        // An open handle preserves ordering and cookies, not authority to
        // respond from cached names after loss of the selected quorum view.
        let Some(rows) = self.directories.handles[&fh].as_deref() else {
            return reply.error(libc::EIO);
        };
        match observe_until_stop(self.runtime, self.stop, self.queue.check_mounted_view()) {
            Ok(Some(())) => super::canonical_mount::directory_page(rows, offset, reply),
            Ok(None) => reply.error(libc::EINTR),
            Err(error) => {
                self.remember_directory_failure("READDIR", error.kind());
                reply.error(libc::EIO);
            }
        }
    }
    fn releasedir(&mut self, _: &Request<'_>, node: u64, fh: u64, _: i32, reply: ReplyEmpty) {
        if node != ROOT || !self.directories.remove(fh) {
            return reply.error(libc::EBADF);
        }
        reply.ok();
    }
    fn statfs(&mut self, _: &Request<'_>, _: u64, reply: ReplyStatfs) {
        // The cluster has no verified capacity result. Do not return the
        // FUSE trait's default successful reply with zero blocks.
        reply.error(libc::EOPNOTSUPP);
    }
    fn fsync(&mut self, _: &Request<'_>, node: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        if self.handles.get(&fh).map(|p| p.0) != Some(node) {
            return reply.error(libc::EBADF);
        }
        self.sync_queue("FSYNC", reply);
    }
    fn fsyncdir(&mut self, _: &Request<'_>, node: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        if node != ROOT || !self.directories.handles.contains_key(&fh) {
            return reply.error(libc::EBADF);
        }
        self.sync_queue("FSYNCDIR", reply);
    }
    fn syncfs(&mut self, _: &Request<'_>, reply: ReplyEmpty) {
        self.sync_queue("SYNCFS", reply);
    }
}

impl Adapter<'_, '_> {
    fn sync_queue(&mut self, operation: &str, reply: ReplyEmpty) {
        // A fenced mount cannot start another edit. A refusal here belongs
        // to that pending edit, never to a later request or a plain barrier.
        let stop_fd = self.stop;
        let stop = async move {
            if let Some(fd) = stop_fd {
                // Leave the signal pending for the session loop.
                fd.readable().await.map(|_| ())
            } else {
                std::future::pending().await
            }
        };
        let sync = self
            .queue
            .sync_until_barrier_stop(|| self.report.writes_need_remount = false, stop);
        match self.runtime.block_on(sync) {
            Ok(true) => reply.ok(),
            Ok(false) => reply.error(libc::EINTR),
            Err(error) => {
                self.report.first_sync_failure.get_or_insert_with(|| {
                    let (phase, error) = match error {
                        FilesystemSyncError::ConfirmEdit(error) => {
                            ("pending edit confirmation", error)
                        }
                        FilesystemSyncError::Barrier(error) => ("quorum barrier", error),
                    };
                    routed_failure(
                        format!(
                            "first sync EIO during {operation} ({phase}: {:?})",
                            error.kind()
                        ),
                        self.queue.first_failed_route(),
                    )
                });
                reply.error(libc::EIO);
            }
        }
    }
}

/// Diagnostics for the stopped session, not evidence of grant return.
#[derive(Default)]
pub struct QuorumMountReport {
    pub first_write_failure: Option<String>,
    pub first_resize_failure: Option<String>,
    pub first_rename_failure: Option<String>,
    pub first_directory_failure: Option<String>,
    pub first_inode_failure: Option<String>,
    pub first_read_failure: Option<String>,
    pub first_lookup_failure: Option<String>,
    pub first_sync_failure: Option<String>,
    // Linux DIRECT_IO can select append's offset from i_size without GETATTR.
    // FSYNC cannot publish a missed i_size change. Keep the fence unless
    // exact retry proves the pending edit never changed the file.
    pub writes_need_remount: bool,
}

const FUSE_DEVICE: &str = "/dev/fuse";

/// Verify local device access and mount target identity before requesting a writer.
pub fn check_quorum_fuse_mount(path: &Path, original: &fs::File) -> io::Result<()> {
    check_fuse_device()?;
    check_fuse_target_identity(path, original)
}

fn check_fuse_device() -> io::Result<()> {
    check_fuse_path()?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(FUSE_DEVICE)
        .map_err(|error| {
            io::Error::new(error.kind(), format!("cannot open /dev/fuse read/write: {error}"))
        })?;
    // The path could have changed since the metadata check. Only a FUSE
    // descriptor is evidence of access. The probe does not attach it.
    check_fuse_identity(&file.metadata()?)
}

fn check_fuse_path() -> io::Result<()> {
    let device = fs::metadata(FUSE_DEVICE).map_err(|error| {
        io::Error::new(error.kind(), format!("cannot inspect /dev/fuse: {error}"))
    })?;
    check_fuse_identity(&device)
}

fn check_fuse_identity(device: &fs::Metadata) -> io::Result<()> {
    if !device.file_type().is_char_device() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "/dev/fuse is not a character device",
        ));
    }
    let major = rustix::fs::major(device.rdev());
    let minor = rustix::fs::minor(device.rdev());
    // Linux registers FUSE with MISC_MAJOR and FUSE_MINOR. This test does
    // not require sysfs in the mount namespace.
    if (major, minor) != (10, 229) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("/dev/fuse is device {major}:{minor}; expected FUSE device 10:229"),
        ));
    }
    Ok(())
}

fn check_fuse_target_identity(path: &Path, original: &fs::File) -> io::Result<()> {
    use rustix::fs::{statx, AtFlags, FileType, StatxFlags, CWD};

    let mask = StatxFlags::TYPE | StatxFlags::INO | StatxFlags::MNT_ID;
    let cannot_verify = |error: rustix::io::Errno| {
        let error = io::Error::from(error);
        io::Error::new(error.kind(), format!("cannot verify mount target identity: {error}"))
    };
    let expected = statx(original, "", AtFlags::EMPTY_PATH, mask).map_err(cannot_verify)?;
    let current = statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, mask).map_err(cannot_verify)?;
    if expected.stx_mask & mask.bits() != mask.bits()
        || current.stx_mask & mask.bits() != mask.bits()
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cannot verify mount target identity: statx did not report inode, type and mount ID",
        ));
    }
    if FileType::from_raw_mode(current.stx_mode.into()) != FileType::Directory
        || expected.stx_dev_major != current.stx_dev_major
        || expected.stx_dev_minor != current.stx_dev_minor
        || expected.stx_ino != current.stx_ino
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mount directory changed before attachment",
        ));
    }
    if expected.stx_mnt_id != current.stx_mnt_id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mount identity changed before attachment",
        ));
    }
    Ok(())
}

/// The blocking FUSE session returns only after the mount has stopped.
/// Caller retains the queue and can then perform an authenticated return.
pub fn run_quorum_mount(
    path: &Path,
    original: &fs::File,
    queue: &mut FilesystemQueue<'_>,
    runtime: &tokio::runtime::Runtime,
    report: &mut QuorumMountReport,
    signals: &HandoffSignals,
) -> io::Result<()> {
    *report = QuorumMountReport::default();
    // The device may have changed during handoff.
    check_fuse_path()?;
    let interrupted = || {
        io::Error::new(
            io::ErrorKind::Interrupted,
            "mount interrupted before attachment",
        )
    };
    let stop = runtime.block_on(async { AsyncFd::new(signals.fd().as_fd()) })?;
    runtime.block_on(async {
        let view = tokio::select! {
            biased;
            ready = stop.readable() => {
                let _ready = ready?;
                return Err(interrupted());
            }
            view = queue.check_native_mount_view() => view,
        };
        view.map_err(|error| {
            io::Error::other(routed_failure(
                format!("pre-mount quorum view check failed ({:?})", error.kind()),
                queue.first_failed_route(),
            ))
        })
    })?;
    if fs::read_dir(path)?.next().transpose()?.is_some() {
        return Err(io::Error::other("need an empty mount directory"));
    }
    if signals.take_pending()? {
        return Err(interrupted());
    }
    // Compare with the pinned path after the quorum wait. Mount ID also
    // distinguishes a bind cover of the same inode. The kernel still
    // looks up the pathname again when it attaches FUSE.
    check_fuse_target_identity(path, original)?;
    let adapter = Adapter::new(
        queue,
        runtime,
        report,
        (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        ),
        Some(&stop),
    );
    let session = fuser::Session::new(
        adapter,
        path,
        &[
            MountOption::RW,
            MountOption::NoDev,
            MountOption::NoSuid,
            MountOption::NoExec,
            MountOption::NoAtime,
            MountOption::DefaultPermissions,
            MountOption::FSName("tidefs-cluster".into()),
        ],
    )?;
    session.run_until_readable(signals.fd().as_fd())
}

/// Dispatch the same canonical filesystem operations over guest FUSE frames.
/// The caller owns transport publication, admission and verified handback.
pub fn serve_quorum_guest<T>(
    queue: &mut FilesystemQueue<'_>,
    runtime: &tokio::runtime::Runtime,
    report: &mut QuorumMountReport,
    owner: (u32, u32),
    serve: impl FnOnce(&mut dyn FnMut(&[u8], bool, usize) -> io::Result<Vec<u8>>) -> io::Result<T>,
) -> io::Result<T> {
    *report = QuorumMountReport::default();
    runtime.block_on(queue.check_mounted_view())?;
    let adapter = Adapter::new(queue, runtime, report, owner, None);
    let mut guest = fuser::GuestSession::new(adapter, owner.0, owner.1, 128 * 1024).allow_remount();
    serve(&mut |frame, priority, capacity| guest.dispatch(frame, priority, capacity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_storage_shares_exact_rows_and_drops_after_last_close() {
        let entries = |name: u8, inode| vec![(vec![name], Nz::new(inode).unwrap())];
        let mut captures = DirectoryCaptures::default();
        // Preload one capture so equality and release can be checked without
        // consulting the host's runtime policy in this unit test.
        let first = Arc::new(entries(b'a', 2));
        let weight = DirectoryCaptures::weight(&first);
        let old = Arc::downgrade(&first);
        captures.insert(0, Some((first, weight, None)));
        captures.insert(64, None);
        for id in 1..64 {
            let prepared = captures.prepare(entries(b'a', 2), ([0; 16], [1; 16])).unwrap();
            assert_eq!(prepared.1, 0);
            captures.insert(id, Some(prepared));
        }
        assert_eq!(captures.charge, weight);
        for id in 0..63 {
            assert!(captures.remove(id));
            assert!(old.upgrade().is_some());
        }
        assert!(captures.remove(63));
        assert!(old.upgrade().is_none());
        assert_eq!(captures.charge, 0);
        assert!(captures.handles[&64].is_none());
    }
}
