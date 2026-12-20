// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only snapshot export sessions.

use std::ffi::OsStr;
use std::io::{self, Seek, SeekFrom, Write};
use std::mem;
use std::path::{Path, PathBuf};

use tidefs_inode_attributes::timestamp::TimestampPolicy;
use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreError};
use tidefs_recovery_loop::RecoveryPolicy;
use tidefs_types_vfs_core::{InodeId, NodeKind};

use crate::error::FileSystemError;
use crate::helpers::parse_absolute_path;
use crate::records::{ContentLayout, ContentManifestObject};
use crate::recovery::{
    load_state_from_transaction_pool_for_dataset, root_commit_from_summary,
    scrub_pool_transaction_for_dataset,
};
use crate::types::{CommittedRootSummary, SnapshotSummary};
use crate::vfs_engine_impl::VfsLocalFileSystem;
use crate::{FileSystemState, LocalFileSystem, LocalFileSystemOpenConfig, Result, SharedPoolDatasetOwner};

enum RetainedSnapshotVerification {
    Read,
    Scrub,
}

fn occupied_snapshot_output() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "requires a new output file; this path already exists",
    )
}

/// Require a vacant snapshot output name in an existing directory.
/// Success does not reserve the path; publication must still refuse replacement.
pub fn check_new_snapshot_output(path: &Path) -> io::Result<()> {
    checked_snapshot_output_name(path).map(|_| ())
}

fn checked_snapshot_output_name(path: &Path) -> io::Result<&OsStr> {
    // Path components can hide a final slash or dot. Check the original
    // spelling before a caller makes the path absolute for the live owner.
    let last = path.as_os_str().as_encoded_bytes().rsplit(|b| *b == b'/').next();
    let name = path.file_name().filter(|_| !matches!(last, Some(b"" | b"." | b"..")))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "output requires a file name"))?;
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(occupied_snapshot_output()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // ENOENT can describe either the output name or its parent.
            let parent = snapshot_output_parent(path);
            let metadata = std::fs::metadata(parent).map_err(|error| {
                io::Error::new(error.kind(), format!("output directory {}: {error}", parent.display()))
            })?;
            if !metadata.is_dir() {
                return Err(io::Error::new(io::ErrorKind::NotADirectory,
                    format!("output parent {} is not a directory", parent.display())));
            }
            Ok(name)
        }
        Err(error) => Err(error),
    }
}

/// Publish a complete snapshot output without replacing an existing path.
/// An existing path could name the source member.
pub fn write_new_snapshot_output(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut output = StagedSnapshotOutput::new(Some(path))?;
    output.file_mut().write_all(bytes)?;
    output.finish(io::sink())
}

/// A private, complete snapshot output awaiting publication. Dropping it
/// without publishing removes the temporary file and directory.
pub struct StagedSnapshotOutput(SnapshotStage);

pub(crate) enum StagedFileLayout {
    Inline(u64),
    Chunked(ContentManifestObject),
}

impl StagedFileLayout {
    #[cfg(target_os = "linux")]
    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Inline(len) => *len,
            Self::Chunked(manifest) => manifest.file_size,
        }
    }
}

enum SnapshotStage {
    File {
        file: tempfile::NamedTempFile,
        destination: PathBuf,
        directory: tempfile::TempDir,
        #[cfg(target_os = "linux")]
        pinned: Option<(std::fs::File, PathBuf)>,
    },
    #[cfg(target_os = "linux")]
    UnnamedFile {
        file: std::fs::File,
        parent: std::fs::File,
        name: std::ffi::OsString,
        destination: PathBuf,
    },
    Stdout(std::fs::File),
}

impl StagedSnapshotOutput {
    #[cfg(target_os = "linux")]
    pub(crate) fn new_live_stdout(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::other("live snapshot spool path must be absolute"));
        }
        let mut output = Self::new_named(path, false)?;
        // Check the actual writer, not a path that may resolve differently.
        // Writes under the Pool borrow must not call back into FUSE.
        if output.is_fuse()? {
            return Err(io::Error::other("live snapshot spool requires a non-FUSE temporary directory"));
        }
        Ok(output)
    }

    #[cfg(target_os = "linux")]
    fn is_fuse(&mut self) -> io::Result<bool> {
        Ok(rustix::fs::fstatfs(self.file_mut())?.f_type as u32 == 0x6573_5546)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn new_live_file(path: &Path) -> io::Result<(Self, bool)> {
        use rustix::fs::{open, fstatfs, Mode, OFlags};

        check_new_snapshot_output(path)?;
        let parent = snapshot_output_parent(path);
        let dir = open(parent, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        if fstatfs(&dir)?.f_type as u32 == 0x6573_5546 {
            // Do not create a destination stage until the retained read succeeds.
            let mut spool = Self::new(None)?;
            if spool.is_fuse()? {
                return Err(io::Error::other("live snapshot spool requires a non-FUSE temporary directory"));
            }
            return Ok((spool, true));
        }
        let mut output = Self::new(Some(path))?;
        // A path may have moved after checking the parent. Check the actual
        // writer before holding the Pool borrow, even on the direct path.
        if output.is_fuse()? {
            return Err(io::Error::other("output moved onto a FUSE filesystem; retry"));
        }
        Ok((output, false))
    }

    pub(crate) fn new(path: Option<&Path>) -> io::Result<Self> {
        let Some(path) = path else {
            // Use an unnamed spool: stdout has no target directory and the
            // authenticated bytes need not be visible in the host namespace.
            return Ok(Self(SnapshotStage::Stdout(tempfile::tempfile()?)));
        };
        Self::new_named(path, true)
    }

    /// Stage an offline output without naming it before publication when supported.
    pub(crate) fn new_offline(destination: Option<&Path>) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        if let Some(path) = destination {
            use rustix::fs::{open, openat, Mode, OFlags};
            use rustix::io::Errno;

            let name = checked_snapshot_output_name(path)?;
            let parent = std::fs::File::from(open(
                snapshot_output_parent(path),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?);
            match openat(
                &parent, ".", OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o666),
            ) {
                Ok(file) => return Ok(Self(SnapshotStage::UnnamedFile {
                    file: file.into(),
                    parent,
                    name: name.to_owned(),
                    destination: path.to_owned(),
                })),
                // Older kernels and filesystems can refuse O_TMPFILE. Do not
                // hide space, permissions, or other ordinary write errors.
                Err(Errno::OPNOTSUPP | Errno::INVAL | Errno::ISDIR | Errno::NOENT | Errno::NOSYS) => {},
                Err(error) => return Err(error.into()),
            }
        }
        Self::new(destination)
    }

    fn new_named(path: &Path, sync_parent: bool) -> io::Result<Self> {
        let name = checked_snapshot_output_name(path)?;
        let parent = snapshot_output_parent(path);
        #[cfg(target_os = "linux")]
        let pinned = if sync_parent {
            use std::os::fd::AsRawFd as _;
            use rustix::fs::{open, Mode, OFlags};

            let dir = std::fs::File::from(open(
                parent, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty(),
            )?);
            // Use one directory for staging, publication and the final sync,
            // even if the caller's parent path is renamed or retargeted.
            let destination = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name);
            Some((dir, destination))
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let _ = (name, sync_parent);
        #[cfg(target_os = "linux")]
        let parent = pinned.as_ref().and_then(|(_, path)| path.parent()).unwrap_or(parent);
        // Stage on the destination filesystem, with private directory access
        // but the same umask-filtered file mode as ordinary output creation.
        let mut builder = tempfile::Builder::new();
        builder.prefix(".tidefs-output-");
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt as _;
        #[cfg(unix)]
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        let directory = builder.tempdir_in(parent)?;
        #[cfg(unix)]
        builder.permissions(std::fs::Permissions::from_mode(0o666));
        let file = builder.tempfile_in(directory.path())?;
        Ok(Self(SnapshotStage::File {
            file, destination: path.to_owned(), directory,
            #[cfg(target_os = "linux")]
            pinned,
        }))
    }

    pub(crate) fn file_mut(&mut self) -> &mut std::fs::File {
        match &mut self.0 {
            SnapshotStage::File { file, .. } => file.as_file_mut(),
            #[cfg(target_os = "linux")]
            SnapshotStage::UnnamedFile { file, .. } => file,
            SnapshotStage::Stdout(file) => file,
        }
    }

    /// Publish a dense staged stream after dropping the Pool borrow.
    #[cfg(all(feature = "replication-io", target_os = "linux"))]
    pub(crate) fn finish_live_stream(mut self, path: &Path, copy_from_host: bool, len: u64) -> io::Result<()> {
        if !copy_from_host {
            return self.finish(io::sink());
        }
        let mut output = Self::new(Some(path))?;
        let src = self.file_mut();
        src.rewind()?;
        if io::copy(src, output.file_mut())? != len {
            return Err(io::Error::other("incomplete staged snapshot send stream"));
        }
        output.finish(io::sink())
    }

    /// Copy the completed host spool only after dropping the Pool borrow.
    #[cfg(target_os = "linux")]
    pub(crate) fn copy_to_file(mut self, path: &Path, layout: StagedFileLayout) -> io::Result<()> {
        use std::io::Read;

        let mut output = Self::new(Some(path))?;
        let src = self.file_mut();
        let dst = output.file_mut();
        let mut copy_range = |offset, len| {
            src.seek(SeekFrom::Start(offset))?;
            dst.seek(SeekFrom::Start(offset))?;
            if io::copy(&mut (&mut *src).take(len), dst)? != len {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short snapshot spool"));
            }
            Ok(())
        };
        // Use the authenticated layout, not the host filesystem's estimate
        // of the temporary file's allocations. Combine adjacent chunks.
        match &layout {
            StagedFileLayout::Inline(len) => copy_range(0, *len)?,
            StagedFileLayout::Chunked(manifest) => {
                let mut start = 0;
                let mut end = 0;
                for chunk in manifest.chunks.iter().filter(|row| !row.is_hole()) {
                    let offset = chunk.chunk_index * u64::from(manifest.chunk_size);
                    if offset != end {
                        if start != end {
                            copy_range(start, end - start)?;
                        }
                        start = offset;
                    }
                    end = offset + u64::from(chunk.len);
                }
                if start != end {
                    copy_range(start, end - start)?;
                }
            }
        }
        dst.set_len(layout.len())?;
        output.finish(io::sink())
    }

    /// Once the source claim is released, publish a new file or copy the
    /// verified spool to stdout without buffering the whole file.
    pub fn finish(self, mut stdout: impl Write) -> io::Result<()> {
        match self.0 {
            SnapshotStage::File {
                file, destination, directory,
                #[cfg(target_os = "linux")]
                pinned,
            } => {
                let target = destination.as_path();
                #[cfg(target_os = "linux")]
                let target = pinned.as_ref().map_or(target, |(_, path)| path.as_path());
                let published = (|| {
                    file.as_file().sync_all()?;
                    file.persist_noclobber(target).map_err(|error| {
                        if error.error.kind() == io::ErrorKind::AlreadyExists {
                            occupied_snapshot_output()
                        } else {
                            error.error
                        }
                    })
                })();
                // Cleanup still needs the pinned parent after a failed sync or
                // publish. On success, the final sync also covers this removal.
                drop(directory);
                published?;
                #[cfg(target_os = "linux")]
                if let Some((parent, _)) = pinned {
                    sync_published_snapshot_parent(&parent, &destination)?;
                }
                Ok(())
            }
            #[cfg(target_os = "linux")]
            SnapshotStage::UnnamedFile { file, parent, name, destination } => {
                use rustix::fs::{linkat, AtFlags, CWD};
                use std::os::fd::AsRawFd as _;

                file.sync_all()?;
                linkat(CWD, format!("/proc/self/fd/{}", file.as_raw_fd()), &parent, name,
                    AtFlags::SYMLINK_FOLLOW).map_err(|error| {
                    if error == rustix::io::Errno::EXIST {
                        occupied_snapshot_output()
                    } else {
                        error.into()
                    }
                })?;
                sync_published_snapshot_parent(&parent, &destination)
            }
            SnapshotStage::Stdout(mut file) => {
                file.sync_all()?;
                file.rewind()?;
                io::copy(&mut file, &mut stdout)?;
                stdout.flush()
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn sync_published_snapshot_parent(parent: &std::fs::File, destination: &Path) -> io::Result<()> {
    parent.sync_all().map_err(|error| io::Error::new(error.kind(), format!(
        "output was named but directory sync failed; inspect {} before retrying: {error}",
        destination.display(),
    )))
}

fn snapshot_output_parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotExportSummary {
    pub snapshot: SnapshotSummary,
    pub exported_root: CommittedRootSummary,
    pub root_inode_id: InodeId,
    pub generation: u64,
}

pub struct SnapshotExportSession {
    summary: SnapshotExportSummary,
    engine: VfsLocalFileSystem,
}

impl SnapshotExportSession {
    #[must_use]
    pub fn summary(&self) -> &SnapshotExportSummary {
        &self.summary
    }

    #[must_use]
    pub fn into_engine(self) -> VfsLocalFileSystem {
        self.engine
    }
}

impl LocalFileSystem {
    pub fn normalize_snapshot_extract_path(path: impl AsRef<str>) -> Result<String> {
        let path = path.as_ref();
        let normalized = if path.is_empty() {
            return Err(FileSystemError::InvalidPath {
                path: path.to_string(),
                reason: "path is empty",
            });
        } else if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        parse_absolute_path(&normalized)?;
        Ok(normalized)
    }

    /// Project a retained snapshot from an already admitted read-only Pool.
    /// The caller must keep the exclusive import claim until the engine stops.
    pub fn into_snapshot_export(
        self,
        snapshot_name: impl AsRef<str>,
        read_cache_budget: tidefs_cache_core::Governor,
    ) -> Result<SnapshotExportSession> {
        if !self.store.pool().is_read_only() {
            return Err(FileSystemError::CorruptState {
                reason: "snapshot export requires a read-only Pool",
            });
        }
        self.project_snapshot_export(snapshot_name, read_cache_budget)
    }

    /// Project a retained snapshot while only the volume sibling can write
    /// to the shared Pool. Never replace a live writable filesystem engine.
    pub fn into_shared_snapshot_export(
        self,
        snapshot_name: impl AsRef<str>,
        read_cache_budget: tidefs_cache_core::Governor,
    ) -> Result<SnapshotExportSession> {
        if self.store.pool().is_read_only() || self.recovery_policy != crate::RecoveryPolicy::ReadOnly {
            return Err(FileSystemError::CorruptState {
                reason: "shared snapshot requires an immutable filesystem engine on a writable Pool",
            });
        }
        self.project_snapshot_export(snapshot_name, read_cache_budget)
    }

    fn project_snapshot_export(
        mut self,
        snapshot_name: impl AsRef<str>,
        read_cache_budget: tidefs_cache_core::Governor,
    ) -> Result<SnapshotExportSession> {
        let (summary, exported_state) = self.load_snapshot_export_state(snapshot_name.as_ref())?;
        // Inode attributes must use the allocation map from the same root
        // as the namespace and contents, not from the live filesystem.
        let allocator = crate::allocator_from_committed_extents(&exported_state)?;
        self.stop_background_scheduler();
        self.state = exported_state;
        self.extent_allocator = std::sync::Arc::new(allocator);
        self.auto_commit = false;
        let owner = SharedPoolDatasetOwner::with_read_cache_budget(self, read_cache_budget);
        let mut engine = VfsLocalFileSystem::from_shared_filesystem(owner).with_read_only();
        engine.set_timestamp_policy(TimestampPolicy::Noatime)?;
        Ok(SnapshotExportSession { summary, engine })
    }

    pub fn extract_snapshot_file(
        root: impl AsRef<Path>,
        snapshot_name: impl AsRef<str>,
        file_path: impl AsRef<str>,
        mut config: LocalFileSystemOpenConfig<'_>,
    ) -> Result<Vec<u8>> {
        let root = root.as_ref();
        let snapshot_name = snapshot_name.as_ref();
        if config.block_devices.is_none() {
            let device_path = Self::default_development_device_path(root);
            if !device_path.exists() {
                return Err(FileSystemError::SnapshotNotFound {
                    name: snapshot_name.to_string(),
                });
            }
        }
        // Keep the normal offline replay policy before selecting the
        // committed snapshot root. Extraction itself does not mutate it.
        config.recovery_policy = RecoveryPolicy::ReplayOnly;
        config.log_device_device_path = None;

        let mut fs = Self::open_with_allocator_policy_and_root_authentication_key(root, config)?;
        fs.extract_snapshot_file_from_open_pool(snapshot_name, file_path)
    }

    pub fn extract_snapshot_file_from_open_pool(
        &mut self,
        snapshot_name: impl AsRef<str>,
        file_path: impl AsRef<str>,
    ) -> Result<Vec<u8>> {
        self.with_snapshot_extract_state(snapshot_name.as_ref(), file_path.as_ref(), |fs, path| {
            fs.read_file(path)
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn stage_snapshot_file_from_open_pool(
        &mut self, snapshot: &str, path: &str, destination: &Path, output: &mut StagedSnapshotOutput,
    ) -> Result<StagedFileLayout> {
        self.with_snapshot_extract_state(snapshot, path, |fs, path| {
            fs.write_selected_snapshot_file(path, Some(destination), output)
        })
    }

    fn with_snapshot_extract_state<T>(
        &mut self, snapshot: &str, path: &str, read: impl FnOnce(&mut Self, &str) -> Result<T>,
    ) -> Result<T> {
        let file_path = Self::normalize_snapshot_extract_path(path)?;
        let (_, exported_state) = self.load_snapshot_export_state(snapshot)?;

        // The exclusive Pool owner protects the snapshot until this
        // synchronous read finishes. A durable export hold is unnecessary
        // here and can consume an unrelated administrative hold on reopen.
        let live_uncommitted_mutation_count = self.uncommitted_mutation_count;
        let live_state = mem::replace(&mut self.state, exported_state);
        let live_write_buffers = mem::take(&mut self.write_buffers);
        let live_auto_commit = mem::replace(&mut self.auto_commit, false);
        let live_recovery_policy =
            mem::replace(&mut self.recovery_policy, RecoveryPolicy::ReadOnly);
        let live_pending_permits = mem::take(&mut self.pending_permits);
        let live_dirty_set = mem::take(&mut self.dirty_set);
        self.uncommitted_mutation_count = 0;
        self.clear_snapshot_extract_caches();

        let read_result = read(self, &file_path);

        self.auto_commit = live_auto_commit;
        self.recovery_policy = live_recovery_policy;
        self.pending_permits = live_pending_permits;
        self.dirty_set = live_dirty_set;
        self.state = live_state;
        self.write_buffers = live_write_buffers;
        self.clear_snapshot_extract_caches();

        self.uncommitted_mutation_count = live_uncommitted_mutation_count;
        read_result
    }

    /// Stage a retained file one authenticated chunk at a time, keeping holes sparse.
    /// Without a destination, stage in an unnamed file in the temporary directory.
    /// The caller must retain the offline Pool claim until this returns and
    /// release it before publishing the returned stage.
    pub fn stage_snapshot_file(
        mut self, snapshot: &str, file_path: &str, destination: Option<&Path>,
    ) -> Result<StagedSnapshotOutput> {
        if !self.store.pool().is_read_only() {
            return Err(FileSystemError::CorruptState {
                reason: "staging an offline snapshot file requires a read-only Pool",
            });
        }
        let path = Self::normalize_snapshot_extract_path(file_path)?;
        let (_, state) = self.load_snapshot_export_state(snapshot)?;
        // Take ownership of this detached filesystem rather than temporarily
        // installing a snapshot in a mounted live owner.
        self.state = state;
        self.clear_snapshot_extract_caches();
        let mut output = StagedSnapshotOutput::new_offline(destination).map_err(|source| StoreError::Io {
            operation: "stage snapshot output",
            path: destination.map_or_else(std::env::temp_dir, Path::to_owned),
            source,
        })?;
        self.write_selected_snapshot_file(&path, destination, &mut output)?;
        Ok(output)
    }

    fn write_selected_snapshot_file(
        &self, path: &str, destination: Option<&Path>, output: &mut StagedSnapshotOutput,
    ) -> Result<StagedFileLayout> {
        let inode = self.lookup(path)?;
        let record = self.inode(inode)?;
        match record.kind() {
            NodeKind::File => (),
            NodeKind::Dir => return Err(FileSystemError::IsDirectory { path: path.into() }),
            kind => return Err(FileSystemError::NotFile { path: path.into(), kind }),
        }
        if self.state.corrupted_inodes.contains(&inode) {
            return Err(FileSystemError::CorruptContent { inode_id: inode });
        }
        let reader = self.mounted_content_reader();
        let layout = reader.read_layout(inode, &record)?;
        let output_error = |source| StoreError::Io {
            operation: "stage snapshot output",
            path: destination.map_or_else(std::env::temp_dir, Path::to_owned),
            source,
        };
        let file = output.file_mut();
        let layout = match layout {
            ContentLayout::Inline(content) => {
                file.write_all(&content.bytes).map_err(output_error)?;
                StagedFileLayout::Inline(content.bytes.len() as u64)
            }
            ContentLayout::Chunked(manifest) => {
                // read_layout checked the manifest's ordering, ranges and size.
                // Omitted and explicit hole rows need no reads or writes.
                let mut position = 0;
                for reference in manifest.chunks.iter().filter(|row| !row.is_hole()) {
                    let chunk = reader.read_chunk(inode, reference)?;
                    if chunk.bytes.len() != reference.len as usize {
                        return Err(FileSystemError::CorruptState {
                            reason: "content frame length differs from manifest",
                        });
                    }
                    let offset = reference.chunk_index * u64::from(manifest.chunk_size);
                    if position != offset {
                        file.seek(SeekFrom::Start(offset)).map_err(output_error)?;
                    }
                    file.write_all(&chunk.bytes).map_err(output_error)?;
                    position = offset + u64::from(reference.len);
                }
                if position < manifest.file_size {
                    file.set_len(manifest.file_size).map_err(output_error)?;
                }
                StagedFileLayout::Chunked(manifest)
            }
        };
        Ok(layout)
    }

    /// Authenticate one retained filesystem transaction without switching the
    /// mounted state.
    pub fn verify_retained_snapshot(&self, name: &str) -> Result<SnapshotSummary> {
        self.verify_retained_snapshot_with(name, RetainedSnapshotVerification::Read)
    }

    /// Verify the retained transaction without substituting a surviving copy
    /// or reconstructing a damaged shard of its metadata.
    pub fn scrub_retained_snapshot(&self, name: &str) -> Result<SnapshotSummary> {
        self.verify_retained_snapshot_with(name, RetainedSnapshotVerification::Scrub)
    }

    fn verify_retained_snapshot_with(
        &self,
        name: &str,
        verification: RetainedSnapshotVerification,
    ) -> Result<SnapshotSummary> {
        let key = crate::helpers::snapshot_name_bytes(name)?;
        let record =
            self.state
                .snapshots
                .get(&key)
                .ok_or_else(|| FileSystemError::SnapshotNotFound {
                    name: name.to_string(),
                })?;
        let pool = self.store.pool();
        if pool.redundancy_policy() == (PoolRedundancyPolicy::Replicated { copies: 2 }) {
            let topology = pool.topology_status();
            if topology.expected_members == 2 && topology.missing_members != 0 {
                return Err(FileSystemError::Unsupported {
                    operation: "snapshot scrub",
                    reason: "both mirror members must be present to verify the retained snapshot",
                });
            }
        }
        let summary = record.summary();
        let root = root_commit_from_summary(&summary.source_root);
        let dataset = self.object_keyspace().dataset_id();
        let auth = self.root_authentication_key;
        match verification {
            RetainedSnapshotVerification::Read => {
                self.ensure_snapshot_record_authority(record)?;
                load_state_from_transaction_pool_for_dataset(pool, dataset, &root, auth)?;
            }
            RetainedSnapshotVerification::Scrub => {
                self.scrub_snapshot_record_authority(record)?;
                scrub_pool_transaction_for_dataset(pool, dataset, &root, auth)?;
            }
        }
        Ok(summary)
    }

    fn load_snapshot_export_state(
        &self,
        snapshot_name: &str,
    ) -> Result<(SnapshotExportSummary, FileSystemState)> {
        let name = crate::helpers::snapshot_name_bytes(snapshot_name)?;
        let record = self.state.snapshots.get(&name).ok_or_else(|| FileSystemError::SnapshotNotFound {
            name: snapshot_name.to_string(),
        })?;
        if !crate::snapshot::snapshot_record_retains_data(record) {
            return Err(FileSystemError::Unsupported {
                operation: "open snapshot data",
                reason: "a bookmark does not retain data",
            });
        }
        self.ensure_snapshot_record_authority(record)?;
        let snapshot = record.summary();
        let exported_root = snapshot.source_root.clone();
        let root = root_commit_from_summary(&exported_root);
        let exported_state = load_state_from_transaction_pool_for_dataset(
            self.store.pool(),
            self.object_keyspace().dataset_id(),
            &root,
            self.root_authentication_key,
        )?;
        let summary = SnapshotExportSummary {
            snapshot,
            exported_root,
            root_inode_id: exported_state.inode_authority.root_inode_id(),
            generation: exported_state.generation,
        };
        Ok((summary, exported_state))
    }

    fn clear_snapshot_extract_caches(&self) {
        self.inode_cache.borrow_mut().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_recovery_loop::RecoveryPolicy;
    use tidefs_types_vfs_core::{Errno, RequestCtx, ROOT_INODE_ID};
    use tidefs_vfs_engine::VfsEngine;

    use crate::human::local_filesystem::StoreOptions;
    use crate::{default_root_authentication_key, LocalStorageAllocatorPolicy};

    fn ctx() -> RequestCtx {
        RequestCtx {
            uid: 0,
            gid: 0,
            pid: 0,
            umask: 0,
            groups: vec![0],
        }
    }

    fn open_config() -> LocalFileSystemOpenConfig<'static> {
        LocalFileSystemOpenConfig {
            options: StoreOptions::test_fast(),
            allocator_policy: LocalStorageAllocatorPolicy::default(),
            root_authentication_key: default_root_authentication_key().expect("auth key"),
            encryption: None,
            compression: None,
            log_device_device_path: None,
            recovery_policy: RecoveryPolicy::default(),
            block_devices: None,
        }
    }

    #[test]
    fn snapshot_export_session_reads_snapshot_and_rejects_mutations() {
        let root = tempfile::tempdir().expect("tempdir");
        {
            let mut fs = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
                .expect("open filesystem");
            fs.create_file("/before.txt", 0o644).expect("create file");
            fs.write_file("/before.txt", 0, b"snapshot bytes")
                .expect("write file");
            fs.create_dir("/dir", 0o755).expect("create dir");
            fs.create_symlink("/link", b"before.txt")
                .expect("create symlink");
            fs.create_snapshot("snap0").expect("create snapshot");
            fs.unlink("/before.txt").expect("unlink live file");
            fs.create_file("/after.txt", 0o644).expect("create after");
        }

        let mut config = open_config();
        config.recovery_policy = RecoveryPolicy::ReadOnly;
        let session = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(root.path(), config)
            .expect("open read-only filesystem")
            .into_snapshot_export("snap0", tidefs_cache_core::Governor::mounted_read_cache())
            .expect("open export");
        let summary = session.summary().clone();
        assert_eq!(summary.snapshot.name, "snap0");
        assert_eq!(summary.exported_root, summary.snapshot.source_root);

        let engine = session.into_engine();
        assert!(engine.is_read_only());
        let ctx = ctx();
        let file = engine
            .lookup(ROOT_INODE_ID, b"before.txt", &ctx)
            .expect("snapshot file lookup");
        let handle = engine
            .open(file.inode_id, 0, &ctx)
            .expect("open snapshot file");
        assert_eq!(
            engine
                .read(&handle, 0, 64, &ctx)
                .expect("read snapshot file"),
            b"snapshot bytes"
        );
        engine.release(&handle).expect("release handle");

        let link = engine
            .lookup(ROOT_INODE_ID, b"link", &ctx)
            .expect("snapshot symlink lookup");
        assert_eq!(
            engine.readlink(link.inode_id, &ctx).expect("read symlink"),
            b"before.txt"
        );
        assert!(engine.lookup(ROOT_INODE_ID, b"dir", &ctx).is_ok());
        assert_eq!(
            engine.lookup(ROOT_INODE_ID, b"after.txt", &ctx),
            Err(Errno::ENOENT)
        );

        assert_eq!(
            engine.create(ROOT_INODE_ID, b"new.txt", 0o644, 0, &ctx),
            Err(Errno::EROFS)
        );
        assert_eq!(engine.write(&handle, 0, b"nope", &ctx), Err(Errno::EROFS));
        assert_eq!(
            engine.unlink(ROOT_INODE_ID, b"before.txt", &ctx),
            Err(Errno::EROFS)
        );

        let live = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
            .expect("reopen live");
        assert!(live.lookup("/before.txt").is_err());
        assert!(live.lookup("/after.txt").is_ok());
    }

    #[test]
    fn snapshot_extract_reads_file_bytes_from_snapshot_root() {
        let root = tempfile::tempdir().expect("tempdir");
        {
            let mut fs = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
                .expect("open filesystem");
            fs.create_dir("/dir", 0o755).expect("create dir");
            fs.create_file("/dir/lost.txt", 0o644).expect("create file");
            fs.write_file("/dir/lost.txt", 0, b"snapshot payload")
                .expect("write file");
            fs.create_snapshot("snap0").expect("create snapshot");
            fs.write_file("/dir/lost.txt", 0, b"live payloaddata")
                .expect("mutate live file");
        }

        let relative = LocalFileSystem::extract_snapshot_file(
            root.path(),
            "snap0",
            "dir/lost.txt",
            open_config(),
        )
        .expect("extract relative path");
        assert_eq!(relative, b"snapshot payload");

        let absolute = LocalFileSystem::extract_snapshot_file(
            root.path(),
            "snap0",
            "/dir/lost.txt",
            open_config(),
        )
        .expect("extract absolute path");
        assert_eq!(absolute, b"snapshot payload");
    }

    #[test]
    fn named_snapshot_extract_reads_only_its_source_dataset_after_reopen() {
        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};

        let dir = tempfile::tempdir().unwrap();
        let datasets = [("alpha", 1u8), ("beta", 2u8)];
        let open = |name| {
            LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
                dir.path(), "tidefs", Default::default(), name, open_config(),
            ).unwrap()
        };
        let mut pool = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            dir.path(),
            open_config(),
        )
        .unwrap();
        for (name, tag) in datasets {
            pool.create_filesystem_dataset(
                name,
                DatasetId::from_bytes([tag; 16]),
                Vec::new(),
                DatasetFlags::default_create(),
                SyncGuarantee::Local,
            )
            .unwrap();
        }
        drop(pool);
        for (name, tag) in datasets {
            let mut fs = open(name);
            fs.create_file("/marker", 0o644).unwrap();
            fs.write_file("/marker", 0, &[tag; 4096]).unwrap();
            fs.create_snapshot("hold").unwrap();
            fs.write_file("/marker", 0, &[tag + 2; 4096]).unwrap();
            fs.sync_all().unwrap();
        }
        for (name, tag) in datasets {
            let mut fs = open(name);
            assert_eq!(
                fs.extract_snapshot_file_from_open_pool("hold", "/marker")
                    .unwrap(),
                [tag; 4096]
            );
            assert_eq!(fs.read_file("/marker").unwrap(), [tag + 2; 4096]);
        }
    }

    #[test]
    fn snapshot_extract_from_open_pool_ignores_live_inode_cache() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
            .expect("open filesystem");
        fs.create_file("/lost.txt", 0o644).expect("create file");
        fs.write_file("/lost.txt", 0, b"snapshot payload")
            .expect("write snapshot file");
        fs.create_snapshot("snap0").expect("create snapshot");
        fs.write_file("/lost.txt", 0, b"live payloaddata")
            .expect("mutate live file");

        assert_eq!(
            fs.read_file("/lost.txt").expect("prime live inode cache"),
            b"live payloaddata"
        );

        let extracted = fs
            .extract_snapshot_file_from_open_pool("snap0", "/lost.txt")
            .expect("extract snapshot file");
        assert_eq!(extracted, b"snapshot payload");
        assert_eq!(
            fs.read_file("/lost.txt")
                .expect("read live file after extract"),
            b"live payloaddata"
        );
    }

    #[test]
    fn snapshot_extract_preserves_operator_hold_across_success_failure_and_reopen() {
        let root = tempfile::tempdir().expect("tempdir");
        let open = || LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast());
        let mut fs = open().expect("open filesystem");
        fs.create_file("/payload", 0o644).expect("create file");
        fs.write_file("/payload", 0, &[1; 8192])
            .expect("write retained bytes");
        fs.create_snapshot("retain").expect("create snapshot");
        let held = fs.hold_snapshot("retain").expect("hold snapshot");
        fs.write_file("/payload", 0, &[2; 8192])
            .expect("overwrite live bytes");
        fs.sync_all().expect("persist live bytes and hold");

        assert_eq!(
            fs.extract_snapshot_file_from_open_pool("retain", "/payload")
                .expect("read retained bytes"),
            [1; 8192],
        );
        assert_eq!(fs.hold_info("retain").expect("hold remains"), held);
        assert!(matches!(
            fs.extract_snapshot_file_from_open_pool("retain", "/absent"),
            Err(FileSystemError::NotFound { .. })
        ));
        assert_eq!(fs.hold_info("retain").expect("hold remains"), held);
        assert_eq!(fs.read_file("/payload").expect("live bytes"), [2; 8192]);
        drop(fs);

        let mut fs = open().expect("reopen filesystem");
        assert_eq!(fs.hold_info("retain").expect("hold survived reopen"), held);
        assert_eq!(
            fs.release_snapshot("retain")
                .expect("explicit release")
                .hold_count,
            0,
        );
    }

    #[test]
    fn snapshot_extract_preserves_live_deferred_commit_counter() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
            .expect("open filesystem");
        fs.create_file("/lost.txt", 0o644).expect("create file");
        fs.write_file("/lost.txt", 0, b"snapshot payload")
            .expect("write snapshot file");
        fs.create_snapshot("snap0").expect("create snapshot");

        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.set_max_uncommitted_mutations(1_000_000)
            .expect("test setup mutation must be admitted");
        fs.write_file("/lost.txt", 0, b"live payloaddata")
            .expect("mutate live file");
        fs.create_dir("/live-only", 0o755)
            .expect("create live-only dir");
        let before = fs.uncommitted_mutation_count();
        assert!(before > 0, "setup should leave deferred live mutations");

        let extracted = fs
            .extract_snapshot_file_from_open_pool("snap0", "/lost.txt")
            .expect("extract snapshot file");
        assert_eq!(extracted, b"snapshot payload");
        assert_eq!(fs.uncommitted_mutation_count(), before);
        assert_eq!(
            fs.read_file("/lost.txt")
                .expect("read live file after extract"),
            b"live payloaddata"
        );
        assert!(fs.lookup("/live-only").is_ok());
    }

    #[test]
    fn snapshot_extract_reports_missing_snapshot_and_path() {
        let root = tempfile::tempdir().expect("tempdir");
        {
            let mut fs = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
                .expect("open filesystem");
            fs.create_snapshot("snap0").expect("create snapshot");
        }

        let missing_snapshot = LocalFileSystem::extract_snapshot_file(
            root.path(),
            "missing",
            "/file.txt",
            open_config(),
        )
        .expect_err("missing snapshot must fail");
        assert!(matches!(
            missing_snapshot,
            FileSystemError::SnapshotNotFound { name } if name == "missing"
        ));

        let missing_path = LocalFileSystem::extract_snapshot_file(
            root.path(),
            "snap0",
            "/missing.txt",
            open_config(),
        )
        .expect_err("missing path must fail");
        assert!(matches!(
            missing_path,
            FileSystemError::NotFound { path } if path == "/missing.txt"
        ));
    }

    #[test]
    fn snapshot_extract_rejects_non_regular_files() {
        let root = tempfile::tempdir().expect("tempdir");
        {
            let mut fs = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
                .expect("open filesystem");
            fs.create_dir("/dir", 0o755).expect("create dir");
            fs.create_symlink("/link", b"dir").expect("create symlink");
            fs.create_snapshot("snap0").expect("create snapshot");
        }

        let dir_err =
            LocalFileSystem::extract_snapshot_file(root.path(), "snap0", "/dir", open_config())
                .expect_err("directory extract must fail");
        assert!(matches!(
            dir_err,
            FileSystemError::IsDirectory { path } if path == "/dir"
        ));

        let link_err =
            LocalFileSystem::extract_snapshot_file(root.path(), "snap0", "/link", open_config())
                .expect_err("symlink extract must fail");
        assert!(matches!(
            link_err,
            FileSystemError::NotFile { path, kind } if path == "/link" && kind == tidefs_types_vfs_core::NodeKind::Symlink
        ));
    }

    #[test]
    fn snapshot_extract_does_not_mutate_live_namespace_or_expose_dot_snapshot() {
        let root = tempfile::tempdir().expect("tempdir");
        {
            let mut fs = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
                .expect("open filesystem");
            fs.create_file("/before.txt", 0o644).expect("create before");
            fs.write_file("/before.txt", 0, b"before")
                .expect("write before");
            fs.create_snapshot("snap0").expect("create snapshot");
            fs.unlink("/before.txt").expect("unlink live before");
            fs.create_file("/after.txt", 0o644).expect("create after");
            fs.write_file("/after.txt", 0, b"after")
                .expect("write after");
        }

        let extracted = LocalFileSystem::extract_snapshot_file(
            root.path(),
            "snap0",
            "/before.txt",
            open_config(),
        )
        .expect("extract removed live file");
        assert_eq!(extracted, b"before");

        let dot_snapshot = LocalFileSystem::extract_snapshot_file(
            root.path(),
            "snap0",
            "/.snapshot/snap0/before.txt",
            open_config(),
        )
        .expect_err("transparent .snapshot browsing must not appear");
        assert!(matches!(dot_snapshot, FileSystemError::NotFound { .. }));

        let live = LocalFileSystem::open_with_options(root.path(), StoreOptions::test_fast())
            .expect("reopen live");
        assert!(live.lookup("/before.txt").is_err());
        assert_eq!(
            live.read_file("/after.txt").expect("read live after"),
            b"after"
        );
    }
}
