// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rustix::fs::{fcntl_add_seals, fcntl_get_seals, fcntl_getfl, memfd_create, MemfdFlags, OFlags, SealFlags};
use rustix::net::{accept_with, bind, connect, listen, recv, recvmsg, send, sendmsg, socket_with, AddressFamily,
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

fn private_directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "host READ requires a private root directory"))
}

const MAGIC: [u8; 8] = *b"TFR1\0\0\0\0";
const WIRE: usize = MAGIC.len() + 2 * 16;
const MAX_FRAME: usize = 1024 * 1024 + 256;
const TIMEOUT: Duration = Duration::from_secs(2);

fn root_peer(socket: &OwnedFd) -> io::Result<()> {
    if rustix::net::sockopt::socket_peercred(socket)?.uid.as_raw() == 0 {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "host READ requires a root peer"))
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid host READ frame")
}

fn seals() -> SealFlags {
    SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL
}

/// One private shared READ service and the exact local import lifetime.
#[doc(hidden)]
pub struct HostReadClient {
    directory: PathBuf,
    import: Weak<File>,
}

impl HostReadClient {
    pub fn new(directory: PathBuf, import: &Arc<File>) -> io::Result<Self> {
        private_directory(&directory)?;
        Ok(Self { directory, import: Arc::downgrade(import) })
    }

    pub(crate) fn post(&self, member: &File, ranges: [(u64, usize); 2]) -> io::Result<PendingRead> {
        let import = self.import.upgrade()
            .ok_or_else(|| io::Error::other("mounted READ lending has stopped"))?;
        let socket = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
        if let Err(error) = connect(&socket, &SocketAddrUnix::new(self.directory.join("read"))?) {
            if std::env::var_os("TIDEFS_QA_NATIVE_ATTRIBUTION").is_some() {
                eprintln!("qa-native-read-transport connect {}", error.raw_os_error());
            }
            return Err(error.into());
        }
        root_peer(&socket)?;
        let output = File::from(memfd_create("tidefs-read-result", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
        let len = ranges.iter().map(|&(_, len)| len).sum::<usize>();
        let mut frame = [0; WIRE];
        frame[..8].copy_from_slice(&MAGIC);
        for (row, (offset, len)) in frame[8..].chunks_exact_mut(16).zip(ranges) {
            row[..8].copy_from_slice(&offset.to_le_bytes());
            row[8..].copy_from_slice(&(len as u64).to_le_bytes());
        }
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        let fds = [member.as_fd(), import.as_fd(), output.as_fd()];
        if !control.push(SendAncillaryMessage::ScmRights(&fds))
            || sendmsg(&socket, &[IoSlice::new(&frame)], &mut control, SendFlags::NOSIGNAL)? != WIRE
        {
            return Err(invalid());
        }
        Ok(PendingRead { socket, output, len, deadline: Instant::now() + TIMEOUT, terminal: false })
    }
}

pub(crate) struct PendingRead {
    socket: OwnedFd,
    output: File,
    len: usize,
    deadline: Instant,
    terminal: bool,
}

impl PendingRead {
    pub(crate) fn completion(&self) -> (BorrowedFd<'_>, Instant) {
        (self.socket.as_fd(), self.deadline)
    }

    pub(crate) fn terminal(&self) -> bool {
        self.terminal
    }

    // A worker sends status after its final media operation and releases
    // the socket only after dropping its request. Neither a client-side
    // deadline nor an interrupted FUSE reply is a provider completion.
    pub(crate) fn poll_terminal(&mut self) -> io::Result<Option<i32>> {
        let mut status = [0; 4];
        let n = loop {
            match recv(&self.socket, &mut status, RecvFlags::TRUNC) {
                Ok((_, n)) => break n,
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        };
        if n == 0 {
            self.terminal = true;
            return Ok(Some(rustix::io::Errno::IO.raw_os_error()));
        }
        if n != status.len() { return Err(invalid()); }
        self.terminal = true;
        Ok(Some(i32::from_le_bytes(status)))
    }

    pub(crate) fn collect(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Some(status) = self.poll_terminal()? else { return Ok(None); };
        if (1..=4095).contains(&status) { return Err(io::Error::from_raw_os_error(status)); }
        if status != 0 || !fcntl_get_seals(&self.output)?.contains(seals())
            || self.output.metadata()?.len() != self.len as u64
        {
            return Err(invalid());
        }
        let mut data = vec![0; self.len];
        self.output.read_exact_at(&mut data, 0)?;
        Ok(Some(data))
    }
}

fn read_request(socket: &OwnedFd) -> io::Result<()> {
    let mut frame = [0; WIRE];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let size = recvmsg(socket, &mut [IoSliceMut::new(&mut frame)], &mut control, RecvFlags::CMSG_CLOEXEC)?;
    if size.bytes != WIRE || frame[..8] != MAGIC || size.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC) {
        return Err(invalid());
    }
    let mut messages = control.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut fds)) = messages.next() else { return Err(invalid()); };
    let member = File::from(fds.next().ok_or_else(invalid)?);
    let import = File::from(fds.next().ok_or_else(invalid)?);
    let output = File::from(fds.next().ok_or_else(invalid)?);
    if fds.next().is_some() { return Err(invalid()); }
    drop(fds);
    if messages.next().is_some() { return Err(invalid()); }
    let ty = member.metadata()?.file_type();
    // The READ pool does not receive a writable member description. The
    // output must be a sealable anonymous file before any output write.
    if (!ty.is_file() && !ty.is_block_device()) || (fcntl_getfl(&member)? & OFlags::ACCMODE) != OFlags::RDONLY
        || !import.metadata()?.is_file() || !fcntl_get_seals(&output)?.is_empty() || output.metadata()?.len() != 0
    {
        return Err(invalid());
    }
    let mut ranges = [(0, 0); 2];
    for (range, row) in ranges.iter_mut().zip(frame[8..].chunks_exact(16)) {
        let offset = u64::from_le_bytes(row[..8].try_into().unwrap());
        let len = u64::from_le_bytes(row[8..].try_into().unwrap());
        if !(1..=MAX_FRAME as u64).contains(&len) || offset.checked_add(len).filter(|&v| v <= i64::MAX as u64).is_none() {
            return Err(invalid());
        }
        *range = (offset, len as usize);
    }
    let mut bytes = vec![0; ranges.iter().map(|&(_, len)| len).max().unwrap()];
    let mut at = 0;
    for (offset, len) in ranges {
        member.read_exact_at(&mut bytes[..len], offset)?;
        output.write_all_at(&bytes[..len], at)?;
        at += len as u64;
    }
    fcntl_add_seals(&output, seals())?;
    drop((import, member, output));
    Ok(())
}

fn serve(listener: &OwnedFd) -> io::Result<()> {
    loop {
        let socket = match accept_with(listener, SocketFlags::CLOEXEC) {
            Err(rustix::io::Errno::INTR) => continue,
            result => result?,
        };
        if root_peer(&socket).is_err()
            || rustix::net::sockopt::set_socket_timeout(&socket, rustix::net::sockopt::Timeout::Recv, Some(TIMEOUT)).is_err()
        {
            continue;
        }
        let status = read_request(&socket).map_or_else(|error| error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error()), |()| 0);
        let _ = send(&socket, &status.to_le_bytes(), SendFlags::NOSIGNAL | SendFlags::DONTWAIT);
    }
}

/// Start the separate host-wide READ executor, never a mount thread.
#[doc(hidden)]
pub fn run_host_read(directory: &Path, workers: usize) -> io::Result<()> {
    if !(1..=16).contains(&workers) || rustix::process::geteuid().as_raw() != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "host READ requires root and 1 to 16 workers"));
    }
    private_directory(directory)?;
    let listener = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
    let path = directory.join("read");
    bind(&listener, &SocketAddrUnix::new(&path)?)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listen(&listener, 8)?;
    let mut threads = Vec::with_capacity(workers);
    for id in 0..workers {
        let fd = listener.try_clone()?;
        threads.push(std::thread::Builder::new().name(format!("tidefs-read-{id}"))
            .spawn(move || serve(&fd))?);
    }
    for thread in threads {
        thread.join().map_err(|_| io::Error::other("host READ worker panicked"))??;
    }
    Ok(())
}
