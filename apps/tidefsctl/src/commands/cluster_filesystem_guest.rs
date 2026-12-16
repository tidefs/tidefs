// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::filesystem_mount::{ClusterFilesystem, WriterStart, with_writer};
use crate::commands::quorum_holder::return_grant;
use rustix::event::{EventfdFlags, eventfd};
use std::{
    fs::File,
    io::{self, Write},
    num::NonZeroU64 as Nz,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use tidefs_canonical_frame::{MAX_PAYLOAD, namespace_wire::valid_name};
use tidefs_delegation_rpc::{GrantOffer, Holder};
use tidefs_guest_ring::{
    FileGrants, FileNamespace, FilePublication, FileRamWindow, GuestOpenAbi, bind_file_peer,
    receive_file_handoff,
};
use tidefs_local_member::{DirectoryEntries, Error, FileRegion, MountSpace, NamedFile, RenameMode};
use tidefs_pool_log::write_rpc::{
    Client, FilesystemObservation as Observe, FilesystemQueue, FilesystemResult as Seen, RecallPoll,
};

#[derive(clap::Args, Debug)]
pub struct Args {
    #[command(flatten)]
    cluster: ClusterFilesystem,
    /// Expected PID of the connected VMM. Pass the control socket and sealed RAM on stdin.
    #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
    vmm_pid: i32,
    #[arg(long, default_value_t = 0)]
    guest_uid: u32,
    #[arg(long, default_value_t = 0)]
    guest_gid: u32,
    #[arg(long)]
    guest_base: u64,
    #[arg(long)]
    ram_bytes: u64,
    #[arg(long, default_value_t = 0)]
    ram_offset: u64,
    #[arg(long)]
    linux_arm64: bool,
    /// Interpret regular-file and directory open flags from an x86-64 Linux guest.
    #[arg(long = "linux-x86-64", conflicts_with = "linux_arm64")]
    linux_x86_64: bool,
}

struct Publication<'a>(&'a Holder, GrantOffer);
impl FilePublication for Publication<'_> {
    fn publish(&self, store: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.0
            .publish_attachment(self.1, store)
            .map_err(|_| io::ErrorKind::PermissionDenied)?
    }
}
struct Namespace<'q, 'h> {
    queue: &'q mut FilesystemQueue<'h>,
    rt: &'q tokio::runtime::Runtime,
    holder: &'h Holder,
    grant: GrantOffer,
    // Resolving a lost resize/write reply can advance i_size without notifying
    // this guest. Require a fresh attach before accepting another mutation.
    needs_reattach: bool,
}
fn backward(err: io::Error) -> Error {
    if err.kind() == io::ErrorKind::StorageFull {
        Error::NoSpace
    } else {
        Error::Io(err)
    }
}
fn unsupported() -> Error {
    Error::Io(io::ErrorKind::Unsupported.into())
}
impl Namespace<'_, '_> {
    fn observed(&mut self, req: Observe<'_>) -> Result<Seen, Error> {
        self.rt
            .block_on(self.queue.observe(req, |value| value))
            .map_err(backward)
    }
    fn inode(&mut self, n: Nz, offset: u64, size: u32) -> Result<(NamedFile, Vec<u8>), Error> {
        match self.observed(Observe::Inode {
            inode: n,
            offset,
            size: size.min(MAX_PAYLOAD as u32),
        })? {
            Seen::File(file, bytes) if file.inode == n => Ok((file, bytes)),
            Seen::Absent => Err(Error::NameNotFound),
            _ => Err(Error::InvalidNamespace),
        }
    }
    fn can_edit(&self) -> Result<(), Error> {
        if self.needs_reattach {
            Err(Error::WriterFenced)
        } else {
            Ok(())
        }
    }
    fn changed(&mut self, result: io::Result<()>) -> Result<(), Error> {
        self.needs_reattach |= self.queue.pending();
        result.map_err(backward)
    }
}
impl<'h> FileNamespace for Namespace<'_, 'h> {
    type Publication = Publication<'h>;

    fn publication(&self) -> Self::Publication {
        Publication(self.holder, self.grant)
    }
    fn is_writable(&self) -> bool {
        true
    }
    fn check_root(&mut self) -> Result<(), Error> {
        match self.observed(Observe::Barrier)? {
            Seen::Absent => Ok(()),
            _ => Err(Error::InvalidNamespace),
        }
    }
    fn check_directory(&mut self) -> Result<(), Error> {
        self.check_root()
    }
    fn check_directory_stream(&mut self) -> Result<(), Error> {
        self.check_root()
    }
    fn check_file(&mut self, n: Nz) -> Result<(), Error> {
        self.inode(n, 0, 0).map(drop)
    }
    fn check_open_file(&mut self, n: Nz) -> Result<(), Error> {
        self.check_file(n)
    }
    fn space(&mut self) -> Result<MountSpace, Error> {
        Err(unsupported())
    }
    fn lookup_entry(&mut self, name: &[u8]) -> Result<NamedFile, Error> {
        valid_name(name).map_err(|_| Error::InvalidName)?;
        match self.observed(Observe::Lookup(name))? {
            Seen::File(file, bytes) if bytes.is_empty() => Ok(file),
            Seen::Absent => Err(Error::NameNotFound),
            _ => Err(Error::InvalidNamespace),
        }
    }
    fn entries(&mut self) -> Result<DirectoryEntries, Error> {
        match self.observed(Observe::Directory)? {
            Seen::Directory(rows) => Ok(rows),
            _ => Err(Error::InvalidNamespace),
        }
    }
    fn info(&mut self, n: Nz) -> Result<(u32, u32), Error> {
        let (file, _) = self.inode(n, 0, 0)?;
        Ok((file.size, file.links))
    }
    fn seek(&mut self, n: Nz, offset: u64, region: FileRegion) -> Result<Option<u64>, Error> {
        let size = u64::from(self.info(n)?.0);
        Ok((offset < size).then_some(match region {
            FileRegion::Data => offset,
            FileRegion::Hole => size,
        }))
    }
    fn read(&mut self, n: Nz, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        self.inode(n, offset, size).map(|(_, bytes)| bytes)
    }
    fn write(&mut self, n: Nz, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.can_edit()?;
        if offset
            .checked_add(data.len() as u64)
            .is_none_or(|end| end > MAX_PAYLOAD as u64)
        {
            return Err(Error::FileTooLarge);
        }
        let result = self.rt.block_on(self.queue.overwrite(n, offset, data));
        self.changed(result)
    }
    fn resize(&mut self, n: Nz, size: u64) -> Result<(), Error> {
        self.can_edit()?;
        if size > MAX_PAYLOAD as u64 {
            return Err(Error::FileTooLarge);
        }
        let result = self.rt.block_on(self.queue.resize(n, size));
        self.changed(result)
    }
    fn rename(&mut self, from: &[u8], to: &[u8], mode: RenameMode) -> Result<(), Error> {
        self.can_edit()?;
        valid_name(from)
            .and_then(|_| valid_name(to))
            .map_err(|_| Error::InvalidName)?;
        if mode == RenameMode::Exchange {
            return Err(unsupported());
        }
        let rows = self.entries()?;
        let found = |name| {
            rows.binary_search_by(|(row, _)| row.as_slice().cmp(name))
                .ok()
                .map(|idx| rows[idx].1)
        };
        let source = found(from).ok_or(Error::NameNotFound)?;
        if let Some(target) = found(to) {
            if mode == RenameMode::NoReplace {
                return Err(Error::NameExists);
            }
            // No distributed orphan pin: never replace a different inode.
            return if target == source {
                Ok(())
            } else {
                Err(unsupported())
            };
        }
        let result = self.rt.block_on(self.queue.rename(from, to));
        self.changed(result)
    }
    fn barrier(&mut self, _: Option<Nz>) -> Result<(), Error> {
        self.rt
            .block_on(self.queue.sync(|| {}))
            .map_err(|error| backward(error.into()))
    }
}

pub(super) fn serve_with_recall<T>(
    c: &Client,
    h: &Holder,
    slot: u64,
    grant: GrantOffer,
    serve: impl FnOnce(&File) -> io::Result<T>,
) -> io::Result<T> {
    let fd = File::from(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?);
    let observer = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let task = thread::Builder::new()
            .name("tidefs-fs-recall".into())
            .spawn_scoped(scope, || {
                let mut slot = slot;
                while !done.load(Ordering::Acquire) {
                    let retired = h.is_retired(grant.serial).unwrap_or(true);
                    let stop = retired
                        || match observer.block_on(c.poll_recall(slot, h, grant.serial)) {
                            Ok(RecallPoll::NoRecall) => false,
                            Ok(RecallPoll::Draining | RecallPoll::Ready(_)) => true,
                            Err(_) => {
                                slot = slot % 3 + 1;
                                false
                            }
                        };
                    if stop {
                        return (&fd).write_all(&1u64.to_ne_bytes());
                    }
                    thread::park_timeout(Duration::from_millis(100));
                }
                Ok(())
            })?;
        struct Done<'a>(&'a AtomicBool, thread::Thread);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
                self.1.unpark();
            }
        }
        let done = Done(&done, task.thread().clone());
        let result = serve(&fd);
        drop(done);
        task.join()
            .map_err(|_| io::Error::other("filesystem recall observer panicked"))??;
        result
    })
}

pub(super) fn run(args: Args) -> io::Result<()> {
    let window = FileRamWindow {
        guest_base: args.guest_base,
        len: args.ram_bytes,
        file_offset: args.ram_offset,
    };
    let (peer, ram) = receive_file_handoff(io::stdin(), args.vmm_pid, window)?;
    peer.set_read_timeout(Some(Duration::from_secs(10)))?;
    peer.set_write_timeout(Some(Duration::from_secs(10)))?;
    let bound = bind_file_peer(peer, &ram, window)?.ok_or(io::ErrorKind::UnexpectedEof)?;
    drop(ram);
    let abi = if args.linux_arm64 {
        GuestOpenAbi::LinuxArm64
    } else if args.linux_x86_64 {
        GuestOpenAbi::LinuxX86_64
    } else {
        GuestOpenAbi::Strict
    };
    with_writer(args.cluster, WriterStart::Direct, None, |c, h, rt, slot, grant| {
        let mut queue = c.attach_filesystem_queue(h, grant, slot)?;
        let view = Namespace {
            queue: &mut queue,
            rt,
            holder: h,
            grant,
            needs_reattach: false,
        };
        let grants = FileGrants::WRITE
            .union(FileGrants::RESIZE)
            .union(FileGrants::RENAME);
        eprintln!("cluster filesystem-guest: writer admitted");
        let scheduled = serve_with_recall(c, h, slot, grant, move |stop| {
            bound.serve(
                view,
                (args.guest_uid, args.guest_gid),
                grants,
                128,
                abi,
                stop,
            )
        });
        // Both normal and terminal worker exits drop the mapping and notifier
        // fds. An unresolved edit still blocks return; never invent completion.
        let returned = rt.block_on(queue.finish_quiesced(return_grant));
        if returned.is_ok() {
            eprintln!("cluster filesystem-guest: writer returned");
        }
        scheduled.and(returned.map(|_| ())).map(|_| ())
    })
}
