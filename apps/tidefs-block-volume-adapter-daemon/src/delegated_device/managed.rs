// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! The ublk descriptor and its direct-I/O buffer never leave this thread.
use super::*;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::os::fd::AsFd;
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::{
        fs::{FileExt, FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    time::Instant,
};
// One fixed request per connection. A client gets bytes, not a descriptor or
// a cache domain. There is no protocol operation to retain server-side state.
const IO_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(25);

/// A fresh local socket for a bounded, one-operation-at-a-time block export.
/// The trusted operator must keep raw ublk access (including device groups and
/// discovery services) private. This does not fence another privileged user.
///
/// Requests are one opcode byte and a little-endian u64 block number. `1`
/// reads a 4 KiB block; `2` writes one and is followed by 4096 bytes; `3`
/// flushes and takes block number zero. The reply starts with a little-endian
/// positive Linux errno (zero on success), followed by 4096 bytes only on a
/// successful read. EOF before a complete reply is not a durability receipt.
pub struct ManagedEndpoint {
    listener: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}
/// Failure of a managed attachment before quorum return.
#[derive(Debug)]
pub enum ManagedStop {
    /// No device allocation was attempted, and no attachment pin remains.
    Unused(io::Error),
    /// Startup or teardown did not supply the required evidence.
    Unconfirmed(io::Error),
}

impl ManagedEndpoint {
    /// Reserve a fresh socket under an existing, privately owned directory.
    pub fn bind(path: PathBuf) -> io::Result<Self> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let m = fs::symlink_metadata(parent)?;
        let owner = rustix::process::geteuid().as_raw();
        if !path.is_absolute() || !m.is_dir() || m.uid() != owner || m.mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "block socket requires an absolute path in a private directory owned by the daemon",
            ));
        }
        let listener = UnixListener::bind(&path)?;
        let identity = socket_identity(&path)?;
        let endpoint = Self {
            listener,
            path,
            identity,
        };
        endpoint.listener.set_nonblocking(true)?;
        Ok(endpoint)
    }

    /// Run a managed writer. Success confirms local teardown, not authority return.
    pub fn run_writer(
        self,
        client: &Client,
        holder: &Holder,
        offer: GrantOffer,
        first: u64,
        stop: Arc<AtomicBool>,
    ) -> Result<(), ManagedStop> {
        let mut device = Device::new(client, holder, offer, first, stop.clone())
            .map_err(ManagedStop::Unconfirmed)?;
        let mut allocation_attempted = false;
        let stopped = self.serve(holder, offer, true, client.volume_bytes(), &stop, |ready| {
            device.serve(
                client,
                holder,
                offer,
                Some(ready),
                Some(&mut allocation_attempted),
            )
        });
        match stopped {
            // serve joined the only consumer and checked clean Linux teardown.
            Ok(()) => device
                .queue
                .finish_quiesced(|| Ok(()))
                .map_err(ManagedStop::Unconfirmed),
            Err(error) if !allocation_attempted => {
                device.queue.finish_unused().map_err(ManagedStop::Unconfirmed)?;
                Err(ManagedStop::Unused(error))
            }
            Err(error) => Err(ManagedStop::Unconfirmed(error)),
        }
    }

    /// Run a peer-backed reader. In addition to kernel/consumer teardown, wait
    /// for the peer receive drain before releasing the local attachment pin.
    /// `on_recall` runs only after the holder has closed admission, not after drain.
    #[cfg(feature = "delegated-peer-reader")]
    pub fn run_peer_reader<'a>(
        self,
        spec: ReaderDevice<'a>,
        sink: tidefs_pool_log::write_rpc::FrameSink<'a>,
        stop: Arc<AtomicBool>,
        on_recall: impl FnOnce() + Send,
    ) -> Result<(), ManagedStop> {
        let mut allocation_attempted = false;
        let stopped = self.serve(
            spec.holder,
            spec.offer,
            false,
            spec.client.volume_bytes(),
            &stop,
            |ready| {
                peer_reader::serve_canonical_with_ready(
                    spec,
                    sink,
                    stop.clone(),
                    Some(ready),
                    &mut allocation_attempted,
                    on_recall,
                )
            },
        );
        match stopped {
            Ok(mut stopped) => stopped
                .finish_until(Instant::now() + IO_WAIT, || Ok(()))
                .map_err(ManagedStop::Unconfirmed),
            Err(error) if !allocation_attempted => Err(ManagedStop::Unused(error)),
            Err(error) => Err(ManagedStop::Unconfirmed(error)),
        }
    }

    fn serve<T>(
        self,
        holder: &Holder,
        offer: GrantOffer,
        writable: bool,
        capacity: u64,
        stop: &Arc<AtomicBool>,
        run: impl FnOnce(Ready<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        thread::scope(|scope| {
            let stop_on_error = Stop(stop.clone());
            let mut observer = None;
            let mut endpoint = Some(self);
            let mut ready = |receipt: tidefs_block_volume_adapter_ublk_control_runtime::fixed_receipt::FixedDeviceReceipt| {
                let endpoint = endpoint.take().ok_or(io::ErrorKind::AlreadyExists)?;
                let stop = Stop(stop.clone());
                observer = Some(thread::Builder::new().spawn_scoped(scope, move || {
                    let disk = receipt.open_direct(writable)?;
                    tidefs_diagnostic_output::message(format_args!("managed block endpoint serving {}", endpoint.path.display()));
                    endpoint.requests(&disk, writable, capacity, &stop.0, holder, offer)
                })?);
                Ok(())
            };
            let queue = run(&mut ready);
            drop(stop_on_error);
            let consumer = observer.map(|worker| worker.join());
            let queue = queue?;
            consumer
                .ok_or_else(|| io::Error::other("managed block disk did not start"))?
                .map_err(|_| io::Error::other("managed block consumer panicked"))??;
            Ok(queue)
        })
    }

    fn requests(
        &self,
        disk: &File,
        writable: bool,
        capacity: u64,
        stop: &AtomicBool,
        holder: &Holder,
        offer: GrantOffer,
    ) -> io::Result<()> {
        let mut block = Aligned([0; BLOCK]);
        while !stop.load(Ordering::Acquire) {
            match self.listener.accept() {
                Ok((client, _)) => {
                    // The client must not hold shutdown open with a partial
                    // request or an unread response. Do not retain its fd.
                    if client.set_nonblocking(true).is_ok() {
                        let _ =
                            request(&client, disk, writable, capacity, &mut block, stop, |buf| {
                                holder
                                    .publish_attachment(offer, || (&client).write(buf))
                                    .map_err(|_| io::ErrorKind::Interrupted)?
                            });
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    wait(&self.listener, PollFlags::IN, POLL)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

fn socket_identity(path: &std::path::Path) -> io::Result<(u64, u64)> {
    let m = fs::symlink_metadata(path)?;
    if !m.file_type().is_socket() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok((m.dev(), m.ino()))
}
impl Drop for ManagedEndpoint {
    fn drop(&mut self) {
        if socket_identity(&self.path).is_ok_and(|id| id == self.identity) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[repr(align(4096))]
struct Aligned([u8; BLOCK]);

fn request(
    socket: &UnixStream,
    disk: &File,
    writable: bool,
    capacity: u64,
    block: &mut Aligned,
    stop: &AtomicBool,
    mut publish: impl FnMut(&[u8]) -> io::Result<usize>,
) -> io::Result<()> {
    let input_deadline = Instant::now() + IO_WAIT;
    let mut header = [0; 9];
    let mut input = socket;
    exact(
        socket,
        PollFlags::IN,
        &mut header,
        stop,
        input_deadline,
        |b| input.read(b),
    )?;
    let index = u64::from_le_bytes(header[1..].try_into().unwrap());
    let offset = index.checked_mul(BLOCK as u64).filter(|&offset| {
        offset
            .checked_add(BLOCK as u64)
            .is_some_and(|end| end <= capacity)
    });
    if header[0] == 2 && offset.is_some() {
        exact(
            socket,
            PollFlags::IN,
            &mut block.0,
            stop,
            input_deadline,
            |b| input.read(b),
        )?;
    }
    if stop.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let result = match (header[0], offset) {
        (1, Some(at)) => disk.read_at(&mut block.0, at).and_then(whole_block),
        (2, Some(at)) if writable => disk.write_at(&block.0, at).and_then(whole_block),
        (2, Some(_)) => Err(io::Error::from_raw_os_error(libc::EROFS)),
        (3, _) if index == 0 => disk.sync_all(),
        _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
    };
    // Bound a slow consumer separately from the admitted ublk operation.
    // Routing to a fresh majority can take longer than the socket budget.
    // A reply still runs through the stop check and holder publication gate.
    let reply_deadline = Instant::now() + IO_WAIT;
    let status = result
        .as_ref()
        .err()
        .map_or(0, |e| e.raw_os_error().unwrap_or(libc::EIO));
    exact(
        socket,
        PollFlags::OUT,
        &mut status.to_le_bytes(),
        stop,
        reply_deadline,
        |b| publish(b),
    )?;
    if status == 0 && header[0] == 1 {
        exact(
            socket,
            PollFlags::OUT,
            &mut block.0,
            stop,
            reply_deadline,
            |b| publish(b),
        )?;
    }
    Ok(())
}
fn whole_block(bytes: usize) -> io::Result<()> {
    if bytes == BLOCK {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(libc::EIO))
    }
}
fn exact(
    socket: &UnixStream,
    flags: PollFlags,
    mut bytes: &mut [u8],
    stop: &AtomicBool,
    deadline: Instant,
    mut transfer: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<()> {
    while !bytes.is_empty() {
        if stop.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        match transfer(bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => bytes = &mut bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => wait(socket, flags, left.min(POLL))?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn wait(fd: &impl AsFd, flags: PollFlags, duration: Duration) -> io::Result<()> {
    let mut fds = [PollFd::new(fd, flags)];
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: duration.subsec_nanos().into(),
    };
    match poll(&mut fds, Some(&timeout)) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_socket_refuses_mutation() {
        let disk = tempfile::tempfile().unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        client.write_all(&[2, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        client.write_all(&[0x5a; BLOCK]).unwrap();
        let mut response = &server;
        request(
            &server,
            &disk,
            false,
            BLOCK as u64,
            &mut Aligned([0; BLOCK]),
            &AtomicBool::new(false),
            |b| response.write(b),
        )
        .unwrap();
        let mut code = [0; 4];
        client.read_exact(&mut code).unwrap();
        assert_eq!(i32::from_le_bytes(code), libc::EROFS);
        assert_eq!(disk.metadata().unwrap().len(), 0);
    }
}
