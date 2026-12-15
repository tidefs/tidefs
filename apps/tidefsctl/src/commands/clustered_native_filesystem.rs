// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Quorum transport for the private kernel VFS endpoint. The adapter owns an
//! exact filesystem grant and queue; Linux owns the mount and final effect.
use crate::commands::quorum_holder::return_grant;
use rustix::{
    event::{self, PollFd, PollFlags},
    mount::{self, FsMountFlags, FsOpenFlags, MountAttrFlags, MoveMountFlags},
};
use std::{
    fs::File,
    future::Future,
    io,
    num::NonZeroU64 as Nz,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::{GrantOffer, Holder};
use tidefs_pool_log::write_rpc::{Client, FilesystemQueue, FilesystemResult, RecallPoll};
use tidefs_posix_filesystem_adapter_daemon::HandoffSignals;

use tidefs_linux_fsverity::native_vfs_endpoint::{
    Arm, BARRIER, Endpoint, INODE, LOOKUP, Message, READ, RENAME, WIRE_BYTES,
};

pub(super) fn open() -> io::Result<Endpoint> {
    Endpoint::open()
}

fn mount_kernel(control: &Endpoint, path: &Path, target: &File) -> io::Result<OwnedFd> {
    let fs = mount::fsopen("tidefs", FsOpenFlags::FSOPEN_CLOEXEC)?;
    mount::fsconfig_set_fd(&fs, "quorum_control", control)?;
    mount::fsconfig_create(&fs)?;
    let detached = mount::fsmount(
        &fs,
        FsMountFlags::FSMOUNT_CLOEXEC,
        MountAttrFlags::MOUNT_ATTR_NOSUID
            | MountAttrFlags::MOUNT_ATTR_NODEV
            | MountAttrFlags::MOUNT_ATTR_NOEXEC,
    )?;
    let old = target.metadata()?;
    let current = path.symlink_metadata()?;
    let pinned = format!("/proc/self/fd/{}", target.as_raw_fd());
    if (old.dev(), old.ino()) != (current.dev(), current.ino())
        || std::fs::read_dir(pinned)?.next().transpose()?.is_some()
    {
        return Err(io::Error::other(
            "kernel mount target changed or is no longer empty",
        ));
    }
    mount::move_mount(
        &detached,
        "",
        target,
        "",
        MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH | MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH,
    )?;
    Ok(detached)
}

fn wire_error() -> io::Error {
    io::Error::from_raw_os_error(libc::EPROTO)
}

async fn dispatch(queue: &mut FilesystemQueue<'_>, request: &Message) -> io::Result<Message> {
    let mut reply = Message {
        incarnation: request.incarnation,
        ticket: request.ticket,
        inode: request.inode,
        offset: request.offset,
        operation: request.operation,
        count: request.count,
        bytes: 0,
        status: 0,
        found: 0,
        size: 0,
        links: 0,
        data: [0; WIRE_BYTES],
    };
    let result = async {
        let name = |n: u32| {
            if !(1..=255).contains(&n) {
                return Err(wire_error());
            }
            request.data.get(..n as usize).ok_or_else(wire_error)
        };
        let inode = || Nz::new(request.inode).ok_or_else(wire_error);
        let observed = match request.operation {
            BARRIER => {
                queue.check_mounted_view().await?;
                return Ok(());
            }
            LOOKUP => queue.lookup(name(request.bytes)?).await?,
            INODE => match queue.mounted_inode(inode()?).await? {
                Some(file) => FilesystemResult::File(file, Vec::new()),
                None => FilesystemResult::Absent,
            },
            READ if request.count > 0 && request.count as usize <= MAX_PAYLOAD => {
                queue
                    .read_range(inode()?, request.offset, request.count)
                    .await?
            }
            RENAME => {
                let left = request
                    .bytes
                    .checked_sub(request.count)
                    .ok_or_else(wire_error)?;
                let from = name(left)?;
                let end = request.bytes as usize;
                let to = request
                    .data
                    .get(left as usize..end)
                    .filter(|to| !to.is_empty() && to.len() <= 255)
                    .ok_or_else(wire_error)?;
                let expected = inode()?;
                // No native-only namespace or edit ID. Validate the Linux operands
                // against one pinned view before assigning a queue operation.
                if queue.rename_operands(from, to).await? != [Some(expected), None] {
                    return Err(io::Error::from_raw_os_error(libc::ESTALE));
                }
                queue.rename(from, to).await?;
                return Ok(());
            }
            _ => return Err(wire_error()),
        };
        match observed {
            FilesystemResult::Absent => (),
            FilesystemResult::File(file, data) => {
                if data.len() > MAX_PAYLOAD || (request.operation != READ && !data.is_empty()) {
                    return Err(wire_error());
                }
                reply.found = file.inode.get();
                reply.size = file.size;
                reply.links = file.links;
                reply.bytes = data.len() as u32;
                reply.data[..data.len()].copy_from_slice(&data);
            }
            _ => return Err(wire_error()),
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        if queue.pending() || e.raw_os_error() == Some(libc::EPROTO) {
            // Not a definitive failure for the edit. Do not return or assign
            // another edit ID after dropping this reply.
            return Err(e);
        }
        reply.found = 0;
        reply.size = 0;
        reply.links = 0;
        reply.bytes = 0;
        reply.status = match e.kind() {
            io::ErrorKind::StorageFull => libc::ENOSPC,
            io::ErrorKind::InvalidInput => libc::EINVAL,
            _ => e
                .raw_os_error()
                .filter(|n| (1..=4095).contains(n))
                .unwrap_or(libc::EIO),
        } as u32;
    }
    Ok(reply)
}

async fn recall(client: &Client, holder: &Holder, grant: GrantOffer, first: u64) -> io::Result<()> {
    let mut routes = client.route_slots(first)?.cycle();
    loop {
        if holder
            .is_retired(grant.serial)
            .map_err(|_| io::ErrorKind::PermissionDenied)?
        {
            return Ok(());
        }
        match client
            .poll_recall(
                routes.next().expect("validated routes"),
                holder,
                grant.serial,
            )
            .await
        {
            Ok(RecallPoll::NoRecall) | Err(_) => (),
            Ok(_) => return Ok(()),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn serve_loop(
    control: &Endpoint,
    signals: &HandoffSignals,
    queue: &mut FilesystemQueue<'_>,
    holder: &Holder,
    grant: GrantOffer,
    rt: &tokio::runtime::Runtime,
    mut recalled: std::pin::Pin<&mut impl Future<Output = io::Result<()>>>,
    mount_result: &mpsc::Receiver<io::Result<OwnedFd>>,
    mounted: &mut Option<OwnedFd>,
) -> io::Result<()> {
    let mut last = 0u64;
    let quantum = event::Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    loop {
        if mounted.is_none() {
            match mount_result.try_recv() {
                Ok(result) => {
                    *mounted = Some(result?);
                    eprintln!("cluster native VFS: writer serving; grant={}", grant.serial);
                }
                Err(mpsc::TryRecvError::Empty) => (),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(io::Error::other("kernel mount worker lost"));
                }
            }
        }
        let progressed = rt.block_on(async {
            tokio::select! {
                biased;
                result = &mut recalled => result.map(|()| true),
                _ = std::future::ready(()) => Ok(false),
            }
        })?;
        if progressed || signals.take_pending()? {
            break;
        }
        let mut p = [
            PollFd::new(control, PollFlags::IN),
            PollFd::new(signals.fd(), PollFlags::IN),
        ];
        match event::poll(&mut p, Some(&quantum)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
            Ok(_)
                if p[0].revents().intersects(PollFlags::HUP | PollFlags::ERR)
                    || p[1].revents().contains(PollFlags::IN) =>
            {
                break;
            }
            Ok(_) if p[0].revents().contains(PollFlags::IN) => (),
            Ok(_) => continue,
        }
        let request = control.take()?;
        if Some(request.ticket) != last.checked_add(1)
            || request.incarnation != grant.scope.incarnation.get()
            || request.status != 0
            || request.found != 0
            || request.size != 0
            || request.links != 0
        {
            return Err(wire_error());
        }
        last = request.ticket;
        let reply = rt.block_on(async {
            let announce = tokio::io::unix::AsyncFd::new(signals.fd().as_fd())?;
            tokio::select! {
                biased;
                result = &mut recalled => result.map(|()| None),
                signaled = announce.readable() => signaled.map(|_| None),
                answer = tokio::time::timeout(Duration::from_secs(15), dispatch(queue, &request)) => {
                    answer.map_err(io::Error::other)?.map(Some)
                }
            }
        })?;
        let Some(reply) = reply else {
            break;
        };
        control.stage(reply)?;
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            let published = holder.publish_attachment(grant, || control.try_publish(last));
            match published.map_err(|_| io::ErrorKind::PermissionDenied)? {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_micros(250));
                }
                r => {
                    r?;
                    break;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn serve(
    control: Endpoint,
    path: &Path,
    target: &File,
    signals: &HandoffSignals,
    client: &Client,
    holder: &Holder,
    rt: &tokio::runtime::Runtime,
    voter: u64,
    grant: GrantOffer,
) -> io::Result<()> {
    let mut queue = client.attach_filesystem_queue(holder, grant, voter)?;
    let arm = Arm {
        pool: grant.scope.pool,
        dataset: grant.scope.dataset,
        holder: grant.scope.holder,
        root: grant.view.root_digest,
        grant: grant.serial.get(),
        incarnation: grant.scope.incarnation.get(),
        applied: grant.view.applied_index.get(),
    };
    let mut mounted = None;
    let served = (|| {
        if signals.take_pending()? {
            return Err(io::ErrorKind::Interrupted.into());
        }
        control.arm(arm)?;
        thread::scope(|scope| {
            let (done, result) = mpsc::sync_channel(1);
            let endpoint = &control;
            let worker = thread::Builder::new()
                .name("tidefs-native-mount".into())
                .spawn_scoped(scope, move || {
                    let _ = done.send(mount_kernel(endpoint, path, target));
                })?;
            let recalled = recall(client, holder, grant, voter);
            let served = serve_loop(
                &control,
                signals,
                &mut queue,
                holder,
                grant,
                rt,
                std::pin::pin!(recalled),
                &result,
                &mut mounted,
            );
            let stopped = control.stop();
            worker
                .join()
                .map_err(|_| io::Error::other("kernel mount worker panicked"))?;
            if mounted.is_none() {
                if let Ok(Ok(fd)) = result.try_recv() {
                    mounted = Some(fd);
                }
            }
            stopped.and(served)
        })
    })();
    control.stop()?;
    if let Some(fd) = mounted.take() {
        let exact = format!("/proc/self/fd/{}", fd.as_raw_fd());
        mount::unmount(exact, mount::UnmountFlags::DETACH)?;
        drop(fd);
    }
    // A detached mount is not drained. Retained O_PATH/files or an uncertain
    // edit keep the reservation. Do not infer return from a local deadline.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match control.drained() {
            Ok(()) => break,
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("kernel drain unconfirmed; writer grant not returned: {e}"),
                ));
            }
        }
    }
    rt.block_on(queue.finish_quiesced(return_grant))?;
    served
}
