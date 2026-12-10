// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::{io, num::NonZeroU64 as Nz};
use tidefs_local_member::{
    AttachedNamespace, DirectoryEntries, Error, FileRegion, MountSpace, NamedFile, RenameMode,
};

type Result<T> = std::result::Result<T, Error>;

/// A synchronous, bounded store to the authorized RAM and used ring. A
/// revocable backend must serialize these stores with recall, after all I/O.
/// The closure must not call the namespace or notify the frontend.
pub trait FilePublication {
    fn publish(&self, store: impl FnOnce() -> io::Result<()>) -> io::Result<()>;
}

/// No separate recall gate for a local file port. Its member lock is owned by
/// the namespace for the life of the queue, not by this reply token.
impl FilePublication for () {
    fn publish(&self, store: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        store()
    }
}

/// Trusted storage backend for an already authorized file queue. Implementors
/// own the attachment lifetime; request parsing, handles and credits stay in
/// the virtiofs worker. No guest request can select the backend or reply gate.
pub trait FileNamespace {
    type Publication: FilePublication;

    fn publication(&self) -> Self::Publication;
    fn is_writable(&self) -> bool;
    fn check_root(&mut self) -> Result<()>;
    fn check_directory(&mut self) -> Result<()>;
    fn check_file(&mut self, n: Nz) -> Result<()>;
    /// After local handle admission, a remote namespace must also verify
    /// current authority before returning an OPEN success.
    fn check_open_file(&mut self, _n: Nz) -> Result<()> {
        Ok(())
    }
    fn space(&mut self) -> Result<MountSpace>;
    fn lookup_entry(&mut self, name: &[u8]) -> Result<NamedFile>;
    fn entries(&mut self) -> Result<DirectoryEntries>;
    fn info(&mut self, n: Nz) -> Result<(u32, u32)>;
    fn seek(&mut self, n: Nz, offset: u64, region: FileRegion) -> Result<Option<u64>>;
    fn read(&mut self, n: Nz, offset: u64, size: u32) -> Result<Vec<u8>>;
    fn write(&mut self, n: Nz, offset: u64, data: &[u8]) -> Result<()>;
    fn resize(&mut self, n: Nz, size: u64) -> Result<()>;
    fn rename(&mut self, from: &[u8], to: &[u8], mode: RenameMode) -> Result<()>;
    fn barrier(&mut self, node: Option<Nz>) -> Result<()>;

    fn create(&mut self, _name: &[u8], _referenced: impl Fn(Nz) -> bool) -> Result<Nz> {
        Err(Error::Io(io::ErrorKind::Unsupported.into()))
    }
    fn link(&mut self, _n: Nz, _name: &[u8]) -> Result<()> {
        Err(Error::Io(io::ErrorKind::Unsupported.into()))
    }
    fn unlink(&mut self, _name: &[u8]) -> Result<()> {
        Err(Error::Io(io::ErrorKind::Unsupported.into()))
    }

    /// Check that a previously captured directory stream is still publishable.
    /// A fixed local attachment's captured rows need no new media operation.
    fn check_directory_stream(&mut self) -> Result<()> {
        Ok(())
    }
}

impl FileNamespace for AttachedNamespace {
    type Publication = ();

    fn publication(&self) {}
    fn is_writable(&self) -> bool {
        AttachedNamespace::is_writable(self)
    }
    fn check_root(&mut self) -> Result<()> {
        AttachedNamespace::check_root(self)
    }
    fn check_directory(&mut self) -> Result<()> {
        AttachedNamespace::check_directory(self)
    }
    fn check_file(&mut self, n: Nz) -> Result<()> {
        AttachedNamespace::check_file(self, n)
    }
    fn space(&mut self) -> Result<MountSpace> {
        AttachedNamespace::space(self)
    }
    fn lookup_entry(&mut self, name: &[u8]) -> Result<NamedFile> {
        AttachedNamespace::lookup_entry(self, name)
    }
    fn entries(&mut self) -> Result<DirectoryEntries> {
        AttachedNamespace::entries(self)
    }
    fn info(&mut self, n: Nz) -> Result<(u32, u32)> {
        AttachedNamespace::info(self, n)
    }
    fn seek(&mut self, n: Nz, offset: u64, region: FileRegion) -> Result<Option<u64>> {
        AttachedNamespace::seek(self, n, offset, region)
    }
    fn read(&mut self, n: Nz, offset: u64, size: u32) -> Result<Vec<u8>> {
        AttachedNamespace::read(self, n, offset, size)
    }
    fn write(&mut self, n: Nz, offset: u64, data: &[u8]) -> Result<()> {
        AttachedNamespace::write(self, n, offset, data)
    }
    fn resize(&mut self, n: Nz, size: u64) -> Result<()> {
        AttachedNamespace::resize(self, n, size)
    }
    fn rename(&mut self, from: &[u8], to: &[u8], mode: RenameMode) -> Result<()> {
        AttachedNamespace::rename(self, from, to, mode)
    }
    fn barrier(&mut self, node: Option<Nz>) -> Result<()> {
        AttachedNamespace::barrier(self, node).map(drop)
    }
    fn create(&mut self, name: &[u8], referenced: impl Fn(Nz) -> bool) -> Result<Nz> {
        AttachedNamespace::create(self, name, referenced)
    }
    fn link(&mut self, n: Nz, name: &[u8]) -> Result<()> {
        AttachedNamespace::link(self, n, name)
    }
    fn unlink(&mut self, name: &[u8]) -> Result<()> {
        AttachedNamespace::unlink(self, name)
    }
}
