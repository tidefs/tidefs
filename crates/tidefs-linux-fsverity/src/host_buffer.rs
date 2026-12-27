// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux fd primitives for the owner and the host I/O service. No member
//! mappings, mutable aliases, or pointers into another process's heap.
use std::fs::File;
use std::io::{self, IoSlice, Write};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::ptr::NonNull;

use rustix::fs::{fcntl_add_seals, fcntl_get_seals, memfd_create, MemfdFlags, SealFlags};

/// A provider may outlive its launching import. Protect even descriptions
/// inherited by the parent without FD_CLOEXEC. Keeping the exec error pipe
/// open until the exec itself preserves spawn's normal failure reporting.
pub fn isolate_provider(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: this is a child-only close-on-exec flag update. No Rust locks,
    // heap operations, borrowed parent references or descriptor closes.
    unsafe {
        command.pre_exec(|| {
            let result = libc::syscall(libc::SYS_close_range, 3_u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC);
            if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        });
    }
}

fn immutable() -> SealFlags {
    SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL
}

/// An immutable transfer, also suitable for retention as a dirty extent.
/// The mapping never outlives its exact sealed file and is never writable.
#[derive(Debug)]
pub struct Image {
    file: File,
    bytes: Mapping,
}

/// The kernel holds the sealed backing file throughout the mapping lifetime.
/// Dirty extents need the bytes, not a descriptor per historical request.
#[derive(Debug)]
pub struct Mapping {
    start: NonNull<u8>,
    length: usize,
}

// SAFETY: publication requires F_SEAL_WRITE (not just FUTURE_WRITE),
// SHRINK, and GROW. All clients have shared read access to immutable bytes.
unsafe impl Send for Mapping {}
// SAFETY: the mapping is released only after the last borrow ends.
unsafe impl Sync for Mapping {}

impl Image {
    pub fn empty() -> io::Result<File> {
        Ok(memfd_create("tidefs-io", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into())
    }

    pub fn seal(file: &File) -> io::Result<()> {
        fcntl_add_seals(file, immutable())?;
        Ok(())
    }

    pub fn copy_from(bytes: &[u8]) -> io::Result<Self> {
        let file = Self::empty()?;
        file.write_all_at(bytes, 0)?;
        Self::seal(&file)?;
        Self::open(file, bytes.len())
    }

    /// Decode into the charged output itself. No descriptor escapes until
    /// the writable mapping is gone and the kernel enforces immutability.
    pub fn initialize(length: usize, fill: impl FnOnce(&mut [u8]) -> io::Result<usize>) -> io::Result<Self> {
        if length == 0 || length > isize::MAX as usize {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let file = Self::empty()?;
        // Reserve the shmem backing before any access via a mapped page.
        rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, length as u64)?;
        fcntl_add_seals(&file, SealFlags::SHRINK | SealFlags::GROW)?;
        {
            struct Initializer(*mut libc::c_void, usize);
            impl Drop for Initializer {
                fn drop(&mut self) {
                    // SAFETY: sole writable mapping, borrowed only inside fill.
                    unsafe { libc::munmap(self.0, self.1) };
                }
            }
            // SAFETY: kernel chooses a new address. This newly created
            // memfd is private and fixed at exactly `length` zeroed bytes.
            let address = unsafe {
                libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED, file.as_raw_fd(), 0)
            };
            if address == libc::MAP_FAILED { return Err(io::Error::last_os_error()); }
            let mapping = Initializer(address, length);
            if mapping.0.is_null() { return Err(io::Error::other("invalid null mapping")); }
            fcntl_add_seals(&file, SealFlags::FUTURE_WRITE)?;
            // SAFETY: the only writable view of this private file. The
            // callback borrows the slice, not its fd, and cannot retain it.
            let output = unsafe { std::slice::from_raw_parts_mut(mapping.0.cast::<u8>(), length) };
            if fill(output)? != length { return Err(io::ErrorKind::InvalidData.into()); }
        }
        Self::seal(&file)?;
        Self::open(file, length)
    }

    /// Gather a framed record directly into transferable storage. Never
    /// build a temporary contiguous frame or retry a short gather as whole.
    pub fn from_slices(parts: &[IoSlice<'_>]) -> io::Result<Self> {
        let length = parts.iter().try_fold(0usize, |n, part| n.checked_add(part.len()))
            .ok_or_else(|| io::Error::other("host frame length overflow"))?;
        let mut file = Self::empty()?;
        if file.write_vectored(parts)? != length { return Err(io::ErrorKind::WriteZero.into()); }
        Self::seal(&file)?;
        Self::open(file, length)
    }

    pub fn is_immutable(file: &File) -> io::Result<bool> {
        Ok(fcntl_get_seals(file)?.contains(immutable()))
    }

    pub fn open(file: File, length: usize) -> io::Result<Self> {
        if length == 0 || length > isize::MAX as usize
            || !Self::is_immutable(&file)?
            || file.metadata()?.len() != length as u64
        {
            return Err(io::Error::other("expected an immutable image of the exact length"));
        }
        // SAFETY: no fixed address; the kernel chooses a new read-only mapping.
        // File contents and size cannot change after the seal check above.
        let address = unsafe {
            libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ, libc::MAP_SHARED,
                file.as_raw_fd(), 0)
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(start) = NonNull::new(address.cast()) else {
            // SAFETY: same arguments as the successful mmap, not yet exposed.
            unsafe { libc::munmap(address, length) };
            return Err(io::Error::other("invalid null mapping"));
        };
        Ok(Self { file, bytes: Mapping { start, length } })
    }

    pub fn file(&self) -> &File { &self.file }
    pub fn into_mapping(self) -> Mapping { self.bytes }
}

impl std::ops::Deref for Image {
    type Target = [u8];
    fn deref(&self) -> &[u8] { &self.bytes }
}

impl std::ops::Deref for Mapping {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: one non-null mapped range of initialized immutable bytes,
        // no longer than isize::MAX. The slice borrows the mapping owner.
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.length) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the only mapping owner, with no outstanding borrows.
        unsafe { libc::munmap(self.start.as_ptr().cast(), self.length) };
    }
}

/// One epoll set per service lane. Only an opaque number crosses the ABI;
/// the caller resolves it against the current slot, never as an fd or pointer.
pub struct ReadySet(OwnedFd);

impl ReadySet {
    pub fn new() -> io::Result<Self> {
        // SAFETY: no pointer arguments. A successful call creates a new fd.
        let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: the fresh descriptor has no other owner.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub fn arm(&self, port: BorrowedFd<'_>, token: u64, first: bool) -> io::Result<()> {
        let mut event = libc::epoll_event {
            events: (libc::EPOLLIN | libc::EPOLLONESHOT) as u32,
            u64: token,
        };
        let op = if first { libc::EPOLL_CTL_ADD } else { libc::EPOLL_CTL_MOD };
        // SAFETY: a single initialized event, copied by the kernel on this call.
        if unsafe { libc::epoll_ctl(self.0.as_raw_fd(), op, port.as_raw_fd(), &mut event) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// One bit per prepaid port, never a descriptor value. EPOLLONESHOT
    /// keeps every observed port disabled until explicitly rearmed.
    pub fn take_mask(&self, wait: bool) -> io::Result<u128> {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 32];
        loop {
            // SAFETY: exactly `events.len()` initialized records. The kernel
            // returns the number written and retains no references to them.
            let count = unsafe {
                libc::epoll_wait(self.0.as_raw_fd(), events.as_mut_ptr(), events.len() as i32,
                    if wait { -1 } else { 0 })
            };
            if count >= 0 {
                let mut mask = 0u128;
                for event in &events[..count as usize] {
                    let token = event.u64;
                    if token >= 128 || mask & (1u128 << token) != 0 {
                        return Err(io::Error::other("invalid host readiness token"));
                    }
                    mask |= 1u128 << token;
                }
                return Ok(mask);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted { return Err(error); }
        }
    }
}
