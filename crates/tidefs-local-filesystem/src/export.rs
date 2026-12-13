// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only snapshot export sessions.

use std::mem;
use std::path::Path;

use tidefs_inode_attributes::timestamp::TimestampPolicy;
use tidefs_recovery_loop::RecoveryPolicy;
use tidefs_types_vfs_core::InodeId;

use crate::error::FileSystemError;
use crate::helpers::parse_absolute_path;
use crate::recovery::{load_state_from_transaction_pool_for_dataset, root_commit_from_summary};
use crate::types::{CommittedRootSummary, SnapshotSummary};
use crate::vfs_engine_impl::VfsLocalFileSystem;
use crate::{FileSystemState, LocalFileSystem, LocalFileSystemOpenConfig, Result, SharedPoolDatasetOwner};

/// Publish a complete snapshot output without replacing an existing path.
/// An existing path could name the source member.
pub fn write_new_snapshot_output(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Write};
    let occupied = || {
        Error::new(
            ErrorKind::AlreadyExists,
            "requires a new output file; this path already exists",
        )
    };
    match std::fs::symlink_metadata(path) {
        Ok(_) => return Err(occupied()),
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // Keep staging on the target filesystem, with private directory access
    // but the same umask-filtered file mode as ordinary output creation.
    let mut builder = tempfile::Builder::new();
    builder.prefix(".tidefs-output-");
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    #[cfg(unix)]
    builder.permissions(std::fs::Permissions::from_mode(0o700));
    let staging = builder.tempdir_in(parent)?;
    #[cfg(unix)]
    builder.permissions(std::fs::Permissions::from_mode(0o666));
    let mut output = builder.tempfile_in(staging.path())?;
    output.write_all(bytes)?;
    output.as_file().sync_all()?;
    output.persist_noclobber(path).map(|_| ()).map_err(|error| {
        if error.error.kind() == ErrorKind::AlreadyExists {
            occupied()
        } else {
            error.error
        }
    })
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
    engine: Option<VfsLocalFileSystem>,
    /// Filesystem root path, stored for hold release on drop.
    root: std::path::PathBuf,
    /// Snapshot name, stored for hold release on drop.
    snapshot_name: String,
}

impl SnapshotExportSession {
    #[must_use]
    pub fn summary(&self) -> &SnapshotExportSummary {
        &self.summary
    }

    #[must_use]
    pub fn into_engine(mut self) -> VfsLocalFileSystem {
        self.engine
            .take()
            .expect("SnapshotExportSession engine already consumed")
    }
}

impl Drop for SnapshotExportSession {
    fn drop(&mut self) {
        // Release the export hold. If the engine is still present
        // (SnapshotExportSession dropped without into_engine()), close it
        // first so the filesystem handle is released, then reopen to
        // release the hold. If the engine was already consumed via
        // into_engine(), skip the reopen attempt and leave the hold
        // for stale-export-hold recovery on the next pool open.
        if self.engine.take().is_some() {
            // Engine dropped here (filesystem closed). Reopen to release.
            if let Ok(mut fs) = LocalFileSystem::open(&self.root) {
                let _ = fs.release_snapshot(&self.snapshot_name);
            }
        }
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

    pub fn open_snapshot_export(
        root: impl AsRef<Path>,
        snapshot_name: impl AsRef<str>,
        mut config: LocalFileSystemOpenConfig<'_>,
        read_cache_budget: tidefs_cache_core::Governor,
    ) -> Result<SnapshotExportSession> {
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
        // The exported engine is read-only, but the source Pool must remain
        // writable long enough to publish and later release its durable
        // snapshot hold. ReplayOnly is the narrow recovery policy that permits
        // that bookkeeping without admitting repair writeback.
        config.recovery_policy = RecoveryPolicy::ReplayOnly;
        config.log_device_device_path = None;

        let root_path = root.to_path_buf();
        let snapshot_name_owned = snapshot_name.to_string();
        let mut fs = Self::open_with_allocator_policy_and_root_authentication_key(root, config)?;
        let (summary, exported_state) = fs.load_snapshot_export_state(&snapshot_name_owned)?;

        // All fallible setup is complete. Acquire an export hold on the
        // snapshot so deletion is blocked while the export session is active.
        fs.hold_snapshot_tagged(&snapshot_name_owned, Some("export"))?;
        fs.stop_background_scheduler();
        fs.state = exported_state;
        fs.auto_commit = false;
        fs.uncommitted_mutation_count = 0;
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        fs.write_buffers.clear();
        fs.pending_permits.clear();
        fs.dirty_set = Default::default();

        let owner = SharedPoolDatasetOwner::with_read_cache_budget(fs, read_cache_budget);
        let mut engine = VfsLocalFileSystem::from_shared_filesystem(owner).with_read_only();
        engine.set_timestamp_policy(TimestampPolicy::Noatime)?;
        Ok(SnapshotExportSession {
            summary,
            engine: Some(engine),
            root: root_path,
            snapshot_name: snapshot_name_owned,
        })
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
        let snapshot_name = snapshot_name.as_ref();
        let file_path = Self::normalize_snapshot_extract_path(file_path)?;
        let (_summary, exported_state) = self.load_snapshot_export_state(snapshot_name)?;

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

        let read_result = self.read_file(&file_path);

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

    /// Authenticate one retained filesystem transaction without switching the
    /// mounted state or reading all file payloads.
    pub fn verify_retained_snapshot(&self, name: &str) -> Result<SnapshotSummary> {
        let key = crate::helpers::snapshot_name_bytes(name)?;
        let record =
            self.state
                .snapshots
                .get(&key)
                .ok_or_else(|| FileSystemError::SnapshotNotFound {
                    name: name.to_string(),
                })?;
        self.ensure_snapshot_record_authority(record)?;
        let summary = record.summary();
        let root = root_commit_from_summary(&summary.source_root);
        load_state_from_transaction_pool_for_dataset(
            self.store.pool(),
            self.object_keyspace().dataset_id(),
            &root,
            self.root_authentication_key,
        )?;
        Ok(summary)
    }

    fn load_snapshot_export_state(
        &mut self,
        snapshot_name: &str,
    ) -> Result<(SnapshotExportSummary, FileSystemState)> {
        let snapshot = self.snapshot_summary(snapshot_name)?;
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

        let session = LocalFileSystem::open_snapshot_export(
            root.path(), "snap0", open_config(), tidefs_cache_core::Governor::mounted_read_cache(),
        )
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
