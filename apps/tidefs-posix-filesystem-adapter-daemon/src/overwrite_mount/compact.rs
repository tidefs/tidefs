// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable read-only compact fixture on the native FUSE session.

use fuser::{
    FileAttr, FileType, Filesystem, KernelConfig, MountOption, ReplyAttr, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, Request, Session,
};
use rustix::event::{poll, PollFd, PollFlags};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io,
    os::fd::BorrowedFd,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};
use tidefs_canonical_frame::{
    overwrite_arena::{Identity, GRAIN_BYTES},
    DatasetId,
};
use tidefs_pool_import::overwrite_arena::compact_qa::{MountedRead, ReadResult, Reader};

const ROOT: u64 = 1;
const FILES: [(u64, &str, u64); 2] = [(2, "alpha", 2 * GRAIN_BYTES), (3, "beta", GRAIN_BYTES)];
const MAX_HANDLES: usize = 64;

struct Job {
    fh: u64,
    ino: u64,
    clip: std::ops::Range<usize>,
    read: MountedRead,
    reply: ReplyData,
}

struct Mount {
    reader: Option<Reader>,
    sockets: PathBuf,
    handles: BTreeMap<u64, u64>,
    next: u64,
    reads: [Option<Job>; 2],
    fenced: bool,
}

fn attr(ino: u64) -> Option<FileAttr> {
    let (kind, len, perm, nlink) = if ino == ROOT {
        (FileType::Directory, 0, 0o555, 2)
    } else {
        (
            FileType::RegularFile,
            FILES.iter().find(|f| f.0 == ino)?.2,
            0o444,
            1,
        )
    };
    Some(FileAttr {
        ino,
        size: len,
        blocks: len / 512,
        atime: UNIX_EPOCH,
        mtime: UNIX_EPOCH,
        ctime: UNIX_EPOCH,
        crtime: UNIX_EPOCH,
        kind,
        perm,
        nlink,
        uid: 0,
        gid: 0,
        rdev: 0,
        blksize: GRAIN_BYTES as u32,
        flags: 0,
    })
}

impl Mount {
    fn wait(&mut self, kernel: BorrowedFd<'_>) -> io::Result<()> {
        loop {
            let kernel_ready = {
                let mut events = Vec::with_capacity(1 + self.reads.len());
                events.push(PollFd::new(&kernel, PollFlags::IN));
                events.extend(
                    self.reads
                        .iter()
                        .flatten()
                        .map(|job| PollFd::from_borrowed_fd(job.read.readiness(), PollFlags::IN)),
                );
                match poll(&mut events, None) {
                    Ok(_) => !events[0].revents().is_empty(),
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            };
            for slot in &mut self.reads {
                let Some(job) = slot.as_ref() else {
                    continue;
                };
                let result = match job.read.poll() {
                    Ok(None) => continue,
                    Ok(Some(result)) => result,
                    Err(_) => {
                        self.fenced = true;
                        ReadResult::Failed
                    }
                };
                let job = slot.take().expect("matched compact completion");
                if self.fenced {
                    job.reply.error(libc::EIO);
                } else if self.handles.get(&job.fh) != Some(&job.ino) {
                    job.reply.error(libc::EBADF);
                } else {
                    match result {
                        ReadResult::Bytes(bytes) => job.reply.data(&bytes[job.clip]),
                        ReadResult::Busy => job.reply.error(libc::EAGAIN),
                        ReadResult::Failed => job.reply.error(libc::EIO),
                    }
                }
            }
            if kernel_ready {
                return Ok(());
            }
        }
    }
}

impl Filesystem for Mount {
    fn init(&mut self, _: &Request<'_>, config: &mut KernelConfig) -> Result<(), i32> {
        let _ = config.add_capabilities(crate::fusewire::init_flags::FUSE_ASYNC_DIO);
        Ok(())
    }

    fn destroy(&mut self) -> Result<(), i32> {
        let Some(reader) = self.reader.take() else {
            return Ok(());
        };
        let in_flight = self.reads.iter().any(Option::is_some);
        self.reads.fill_with(|| None);
        if in_flight || self.fenced {
            return Err(libc::EIO);
        }
        reader.finish().map_err(|error| {
            eprintln!("compact import release: {error}");
            libc::EIO
        })
    }

    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let found = FILES
            .iter()
            .find(|f| parent == ROOT && name == f.1)
            .and_then(|f| attr(f.0));
        match found {
            Some(found) => reply.entry(&Duration::ZERO, &found, 1),
            None => reply.error(libc::ENOENT),
        }
    }

    fn getattr(&mut self, _: &Request<'_>, ino: u64, reply: ReplyAttr) {
        match attr(ino) {
            Some(found) => reply.attr(&Duration::ZERO, &found),
            None => reply.error(libc::ENOENT),
        }
    }

    fn readdir(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        _: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        if ino != ROOT {
            reply.error(libc::ENOTDIR);
            return;
        }
        let Ok(start) = usize::try_from(offset) else {
            reply.error(libc::EINVAL);
            return;
        };
        let rows = [
            (ROOT, FileType::Directory, "."),
            (ROOT, FileType::Directory, ".."),
        ]
        .into_iter()
        .chain(
            FILES
                .into_iter()
                .map(|(ino, name, _)| (ino, FileType::RegularFile, name)),
        );
        for (i, (ino, kind, name)) in rows.enumerate().skip(start) {
            if reply.add(ino, (i + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        if flags & (libc::O_ACCMODE | libc::O_TRUNC | libc::O_APPEND) != libc::O_RDONLY {
            reply.error(libc::EROFS);
            return;
        }
        if !FILES.iter().any(|f| f.0 == ino) {
            reply.error(libc::ENOENT);
            return;
        }
        if self.handles.len() >= MAX_HANDLES {
            reply.error(libc::EMFILE);
            return;
        }
        let Some(next) = self.next.checked_add(1) else {
            reply.error(libc::EOVERFLOW);
            return;
        };
        self.next = next;
        self.handles.insert(next, ino);
        reply.opened(next, fuser::open::FOPEN_DIRECT_IO);
    }

    fn release(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        _: i32,
        _: Option<u64>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        if self.handles.get(&fh) != Some(&ino) {
            reply.error(libc::EBADF);
            return;
        }
        self.handles.remove(&fh);
        reply.ok();
    }

    fn read(
        &mut self,
        _: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyData,
    ) {
        if self.fenced {
            reply.error(libc::EIO);
            return;
        }
        if self.handles.get(&fh) != Some(&ino) {
            reply.error(libc::EBADF);
            return;
        }
        let Ok(offset) = u64::try_from(offset) else {
            reply.error(libc::EINVAL);
            return;
        };
        let len = FILES[(ino - 2) as usize].2;
        if size == 0 || offset >= len {
            reply.data(&[]);
            return;
        }
        let Some(slot) = self.reads.iter_mut().find(|slot| slot.is_none()) else {
            reply.error(libc::EAGAIN);
            return;
        };
        let start = offset % GRAIN_BYTES;
        let count = u64::from(size).min(len - offset).min(GRAIN_BYTES - start);
        let mapping = if ino == 2 {
            (offset / GRAIN_BYTES) as usize
        } else {
            2
        };
        match self
            .reader
            .as_mut()
            .expect("active compact mount")
            .submit(&self.sockets, mapping)
        {
            Ok(read) => {
                *slot = Some(Job {
                    fh,
                    ino,
                    clip: start as usize..(start + count) as usize,
                    read,
                    reply,
                })
            }
            Err(_) => reply.error(libc::EIO),
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = self.destroy();
    }
}

pub fn run(
    member: &Path,
    target: &Path,
    locks: &Path,
    sockets: &Path,
    name: &str,
    id: Identity,
    dataset: DatasetId,
    key: &[u8; 32],
) -> Result<(), String> {
    if !name.starts_with("compact-qa-")
        || !target.is_absolute()
        || !target.is_dir()
        || !std::fs::symlink_metadata(member).is_ok_and(|m| m.is_file())
    {
        return Err(
            "compact mount requires a disposable regular member and existing absolute mountpoint"
                .into(),
        );
    }
    let reader =
        Reader::open(member, locks, id, dataset, key).map_err(|error| error.to_string())?;
    let mount = Mount {
        reader: Some(reader),
        sockets: sockets.into(),
        handles: BTreeMap::new(),
        next: 0,
        reads: [None, None],
        fenced: false,
    };
    let options = [
        MountOption::RO,
        MountOption::FSName(name.into()),
        MountOption::DefaultPermissions,
        MountOption::NoDev,
        MountOption::NoSuid,
        MountOption::NoExec,
    ];
    let mut session = Session::new(mount, target, &options).map_err(|error| error.to_string())?;
    session
        .run_with_io(Mount::wait)
        .map_err(|error| error.to_string())
}
