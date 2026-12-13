// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Temporary projection for the disposable allocation trial. The bounded
//! allocator supplies the only keys of interest. The authenticated file
//! root supplies reachability, including its typed snapshot sources.
use super::*;
use tidefs_local_object_store::pool::{PrepublicationLeaf, RawReceiptIdentity};
use tidefs_local_object_store::IntegrityDigest64;

// A production release must use a bounded delta, not scan each snapshot.
const MAX_ENTRIES: u64 = 4096;

const MAX_CACHED_EDGES: usize = 8192;

/// Live-owner publication evidence, not a read cache. A new import starts
/// empty. A changed receipt or payload location forces strict verification.
#[derive(Debug, Default)]
pub(crate) struct ParentEvidence {
    parents: BTreeMap<ObjectKey, VerifiedParent>,
    edges: usize,
    #[cfg(test)]
    strict_checks: usize,
    #[cfg(test)]
    edit_visits: Vec<usize>,
}

#[derive(Debug)]
struct VerifiedParent {
    witness: RawReceiptIdentity,
    signed_checksum: IntegrityDigest64,
    children: BTreeMap<ObjectKey, PrepublicationLeaf>,
}

impl ParentEvidence {
    fn remember(&mut self, key: ObjectKey, parent: VerifiedParent) {
        if let Some(old) = self.parents.remove(&key) { self.edges -= old.children.len(); }
        if self.edges + parent.children.len() > MAX_CACHED_EDGES {
            self.parents.clear();
            self.edges = 0;
        }
        if parent.children.len() <= MAX_CACHED_EDGES {
            self.edges += parent.children.len();
            self.parents.insert(key, parent);
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Protection {
    pub(super) live: BTreeSet<ObjectKey>,
    pub(super) retained: BTreeSet<ObjectKey>,
}

pub(super) fn project(
    runtime: &PoolRuntime,
    dataset: DatasetId,
    updates: &[DatasetRootUpdate<'_>],
    successor: &IndexedTransactionManifest,
    tracked: &BTreeMap<ObjectKey, PrepublicationLeaf>,
    auth_key: RootAuthenticationKey,
    evidence: &mut ParentEvidence,
) -> Result<Protection> {
    if tracked.is_empty() {
        return Ok(Protection::default());
    }
    let keyspace = FilesystemObjectKeyspace::new(dataset);
    let mut protection = Protection {
        live: protected_births(runtime.pool(), keyspace, successor, tracked, evidence)?,
        retained: BTreeSet::new(),
    };
    for source in runtime.trial_filesystem_snapshot_sources(dataset, updates)? {
        let bytes = runtime.load_root_reference(source)?;
        let root = decode_root_commit(&bytes)?;
        if root.generation != source.semantic_generation || root.manifest_entry_count > MAX_ENTRIES {
            return Err(FileSystemError::CorruptState {
                reason: "detached allocation snapshot source differs or exceeds trial bound",
            });
        }
        let auth = validate_root_authentication_record(&root, auth_key)?;
        let marker = get_pool_transaction_metadata(runtime.pool(), keyspace.transaction_manifest(root.transaction_id))?
            .ok_or(FileSystemError::CorruptState { reason: "detached allocation snapshot manifest missing" })?;
        let bytes = read_transaction_manifest_payload(keyspace, root.transaction_id, marker,
            Some(root.manifest_entry_count), |key| get_pool_transaction_metadata(runtime.pool(), key))?;
        let manifest = crate::recovery::validate_indexed_root_transaction_manifest_bytes(&root, &auth, &bytes)?;
        protection.retained.extend(protected_births(runtime.pool(), keyspace, &manifest, tracked, evidence)?);
    }
    Ok(protection)
}

/// Compare associations in the two authenticated manifests. The unchanged
/// selected rows need no projection; a changed parent still requires the
/// same strict verification, even if it names an unchanged child key.
pub(super) fn project_live_edits(
    pool: &Pool,
    dataset: DatasetId,
    prior: &IndexedTransactionManifest,
    successor: &IndexedTransactionManifest,
    evidence: &mut ParentEvidence,
) -> Result<(BTreeSet<ObjectKey>, BTreeSet<ObjectKey>)> {
    let chunk = TransactionManifestObjectRole::VersionedContentChunk;
    let mut tracked = pool.trial_pending_file_bodies()
        .map(|body| (body.key, body.file_leaf())).collect::<BTreeMap<_, _>>();
    let mut add = |key| {
        if let Some(body) = pool.trial_file_body(key) { tracked.insert(key, body.file_leaf()); }
    };
    for entry in &prior.manifest().entries {
        if entry.role == chunk && successor.entry(entry.object_key).is_none_or(|next| next.role != chunk) {
            add(entry.object_key);
        }
    }
    for entry in &successor.manifest().entries {
        if entry.role == chunk && (prior.entry(entry.object_key) != Some(entry)
            || prior.content_parent(entry.object_key) != successor.content_parent(entry.object_key))
        { add(entry.object_key); }
    }
    #[cfg(test)]
    evidence.edit_visits.push(tracked.len());
    let live = protected_births(pool, FilesystemObjectKeyspace::new(dataset), successor, &tracked, evidence)?;
    Ok((tracked.into_keys().collect(), live))
}

fn protected_births(
    pool: &Pool,
    keyspace: FilesystemObjectKeyspace,
    manifest: &IndexedTransactionManifest,
    tracked: &BTreeMap<ObjectKey, PrepublicationLeaf>,
    evidence: &mut ParentEvidence,
) -> Result<BTreeSet<ObjectKey>> {
    let invalid = || FileSystemError::CorruptState {
        reason: "detached allocation differs from authenticated chunk reference",
    };
    let entries = &manifest.manifest().entries;
    let mut parents = BTreeMap::<usize, Vec<(ObjectKey, PrepublicationLeaf)>>::new();
    for (&key, &birth) in tracked {
        let Some(at) = manifest.position(key) else { continue; };
        check_row(&entries[at], birth.checksum)?;
        let parent = (0..at).rev().take(MAX_ENTRIES as usize)
            .find(|&index| entries[index].role != TransactionManifestObjectRole::VersionedContentChunk)
            .filter(|&index| entries[index].role == TransactionManifestObjectRole::VersionedContent)
            .ok_or_else(invalid)?;
        parents.entry(parent).or_default().push((key, birth));
    }
    let mut protected = BTreeSet::new();
    for (parent, children) in parents {
        let object = &entries[parent];
        let witness = pool.raw_receipt_identity(DeviceIoClass::Data, object.object_key);
        if let Some(known) = evidence.parents.get(&object.object_key) {
            if Some(known.witness) == witness && known.signed_checksum == object.checksum
                && children.iter().all(|(key, birth)| known.children.get(key) == Some(birth))
            {
                protected.extend(children.into_iter().map(|(key, _)| key));
                continue;
            }
        }
        #[cfg(test)]
        { evidence.strict_checks += 1; }
        // Bound transfer before reading the affected layout. The strict read
        // must agree with this exact receipt and the signed parent row.
        let receipt = pool.placement_receipt_for_key(DeviceIoClass::Data, object.object_key)?
            .filter(|receipt| receipt.payload_len <= 256 * 1024).ok_or_else(invalid)?;
        let (bytes, observed) = pool.get_with_current_receipt(DeviceIoClass::Data, object.object_key)?
            .ok_or_else(invalid)?;
        if observed != receipt || checksum64(&bytes) != object.checksum {
            return Err(invalid());
        }
        let ContentLayout::Chunked(layout) = decode_content_layout(&bytes)? else { return Err(invalid()); };
        if keyspace.content(layout.inode_id, layout.data_version) != object.object_key {
            return Err(invalid());
        }
        let expected: BTreeMap<_, _> = children.into_iter().collect();
        let mut remaining = expected.len();
        for chunk in layout.chunks {
            if chunk.is_hole() { continue; }
            let key = keyspace.content_chunk(layout.inode_id, chunk.data_version, chunk.chunk_index);
            let Some(birth) = expected.get(&key) else { continue; };
            if birth.generation == 0 || chunk.placement_receipt_generation != birth.generation
                || chunk.checksum != birth.checksum || !protected.insert(key)
            {
                return Err(invalid());
            }
            remaining -= 1;
        }
        if remaining != 0 { return Err(invalid()); }
        if let Some(witness) = witness {
            evidence.remember(object.object_key, VerifiedParent {
                witness, signed_checksum: object.checksum, children: expected,
            });
        }
    }
    Ok(protected)
}

fn check_row(entry: &TransactionManifestEntry, checksum: tidefs_local_object_store::IntegrityDigest64) -> Result<()> {
    if entry.role == TransactionManifestObjectRole::VersionedContentChunk && entry.checksum == checksum {
        return Ok(());
    }
    Err(FileSystemError::CorruptState { reason: "detached allocation differs from authenticated chunk row" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LocalFileSystem, RecoveryPolicy, StoreOptions};
    use tidefs_pool_runtime::ROOT_DATASET_ID;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root and TIDEFS_QA_APPEND_PROBE built by instrument-append-provider.py"]
    fn detached_pts_held_write_leaves_other_slot_available_to_publisher() {
        use std::{fs::{File, OpenOptions}, io::Write, os::unix::fs::PermissionsExt, process::Command,
            sync::Arc, time::{Duration, Instant}};
        struct Worker(std::process::Child);
        impl Drop for Worker {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let probe = std::env::var_os("TIDEFS_QA_APPEND_PROBE").expect("instrumented WRITE provider");
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        File::create(&member).unwrap().set_len(128 << 20).unwrap();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), std::slice::from_ref(&member), "tidefs", Default::default(),
                StoreOptions::default(), RootAuthenticationKey::demo_key(), policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs.enable_idle_reclaim();
            fs
        };
        let mut fs = open(RecoveryPolicy::default());
        for path in ["/first", "/second"] {
            fs.create_file(path, crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        }
        fs.sync_all().unwrap();
        fs.enable_detached_filesystem_trial(32).unwrap();
        fs.set_auto_commit(false).unwrap();
        let socket = dir.path().join("io");
        let held = dir.path().join("held");
        let release = dir.path().join("release");
        std::fs::create_dir(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(Command::new("mkfifo").args(["-m", "600"]).arg(&release).status().unwrap().success());
        let mut gate = OpenOptions::new().read(true).write(true).open(&release).unwrap();
        let mut worker = Worker(Command::new(probe).arg(&socket).arg("1")
            .env("QA_APPEND_A", &member).env("QA_APPEND_HELD", &held).env("QA_APPEND_RELEASE", &release)
            .spawn().unwrap());
        let mut wait_until = |predicate: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !predicate() {
                assert!(worker.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                    "WRITE provider rendezvous timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_until(&|| socket.join("append-write").exists());
        let fence = Arc::new(File::create(dir.path().join("test-claim")).unwrap());
        let transfer_key = ObjectKey::from_name(b"held unselected detached frame");
        let held_bytes = vec![0x31; 128 * 1024];
        let pool = fs.pool_runtime_mut("configure detached test").unwrap().pool_mut();
        pool.trial_enable_hosted_detached_writer(socket, &fence).unwrap();
        let (member_id, arena) = pool.trial_body_group().unwrap().unwrap();
        let mut pending = pool.trial_post_detached_file_write(transfer_key, &held_bytes).unwrap().unwrap();
        wait_until(&|| std::fs::read_to_string(&held).is_ok_and(|text| !text.is_empty()));
        assert_eq!(std::fs::read_to_string(&held).unwrap().parse::<u64>().unwrap(), arena.start);
        assert!(pool.trial_file_bodies().next().is_none(), "a transfer reservation is not a selected body");
        assert!(!pool.private_append_pending(), "detached data must not own the append frontier");
        assert!(matches!(pool.trial_write_body(0, transfer_key, b"unrelated raw write"),
            Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::WouldBlock));
        assert!(matches!(pool.trial_post_detached_file_write(transfer_key, &held_bytes),
            Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::WouldBlock));

        let write = |fs: &mut LocalFileSystem, path: &str, data: &[u8]| {
            fs.write_file(path, 0, data).unwrap();
            fs.sync_inode(fs.stat(path).unwrap().inode_id).unwrap();
        };
        let data = vec![0x52; 128 * 1024];
        let generation = fs.pool_runtime().generation();
        write(&mut fs, "/first", &data);
        assert_eq!(fs.pool_runtime().generation(), generation + 1);
        let sibling = fs.pool_runtime().pool().trial_file_bodies().next().unwrap();
        assert_eq!(sibling.slot, 1);
        assert_eq!(fs.pool_runtime().pool().trial_body_group().unwrap().unwrap(), (member_id, arena));
        let pool = fs.pool_runtime_mut("collect detached test").unwrap().pool_mut();
        pending = pool.trial_collect_detached_file_write(pending, false).unwrap().expect("worker is held");
        gate.write_all(b"g").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while let Some(waiting) = pool.trial_collect_detached_file_write(pending, false).unwrap() {
            pending = waiting;
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!pool.trial_file_bodies().any(|row| row.key == transfer_key));
        write(&mut fs, "/second", &held_bytes);
        assert!(fs.pool_runtime().pool().trial_file_bodies().any(|row| row.slot == 0 && row.key != transfer_key));
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(fs.read_file("/first").unwrap(), data);
        assert_eq!(fs.read_file("/second").unwrap(), held_bytes);
    }

    #[test]
    fn detached_pts_held_read_excludes_slot_after_last_root_releases() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(128 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            dir.path(), std::slice::from_ref(&member), "tidefs", Default::default(),
            StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
        ).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        for path in ["/first", "/second", "/third"] {
            fs.create_file(path, crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        }
        fs.sync_all().unwrap();
        fs.enable_detached_filesystem_trial(32).unwrap();
        fs.set_auto_commit(false).unwrap();
        let first = vec![0x31; 128 * 1024];
        let second = vec![0x52; 128 * 1024];
        let third = vec![0x73; 128 * 1024];
        let write = |fs: &mut LocalFileSystem, path: &str, data: &[u8]| {
            fs.write_file(path, 0, data).unwrap();
            fs.sync_inode(fs.stat(path).unwrap().inode_id).unwrap();
        };
        let rows = |fs: &LocalFileSystem| fs.pool_runtime().pool().trial_file_bodies().collect::<Vec<_>>();
        write(&mut fs, "/first", &first);
        fs.create_snapshot("hold").unwrap();
        let record = fs.stat("/first").unwrap();
        let inode = record.inode_id;
        let old = rows(&fs)[0];
        let selected = fs.mounted_content_reader().prepare_trial_chunk(&record, 0, first.len()).unwrap().unwrap();
        assert!(fs.mounted_content_reader().prepare_trial_chunk(&record, 0, first.len()).unwrap().is_none());
        std::thread::scope(|scope| {
            let (release, held) = std::sync::mpsc::channel();
            let read = scope.spawn(move || {
                held.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                selected.read().unwrap()
            });
            fs.truncate_file("/first", 0).unwrap();
            fs.sync_inode(inode).unwrap();
            fs.delete_snapshot("hold").unwrap();
            assert!(rows(&fs).is_empty());
            write(&mut fs, "/second", &second);
            let intervening = rows(&fs)[0];
            assert_eq!(intervening.slot, old.slot + 1);
            release.send(()).unwrap();
            assert_eq!(read.join().unwrap(), first);
        });
        write(&mut fs, "/third", &third);
        let new = rows(&fs).into_iter().find(|row| row.slot == old.slot).unwrap();
        assert!(new.birth > old.birth);
        assert!(fs.pool_runtime().pool().trial_read_file_body(old.key, old.file_leaf().generation).is_err());
        assert_eq!(fs.read_file("/second").unwrap(), second);
        assert_eq!(fs.read_file("/third").unwrap(), third);
    }

    #[test]
    fn mounted_commit_reuses_only_exact_detached_parent_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(128 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            dir.path(), std::slice::from_ref(&member), "tidefs", Default::default(),
            StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
        ).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.set_auto_commit(false).unwrap();
        fs.create_file("/file", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.sync_all().unwrap();
        fs.enable_detached_filesystem_trial(32).unwrap();
        let inode = fs.stat("/file").unwrap().inode_id;
        let first = vec![0x21; 128 * 1024];
        fs.write_file("/file", 0, &first).unwrap();
        fs.sync_inode(inode).unwrap();
        let evidence = |fs: &LocalFileSystem| fs.filesystem.publication_chunk_evidence.detached_parents.strict_checks;
        let checked = evidence(&fs);
        assert!(checked > 0);
        fs.create_file("/unrelated", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.sync_all().unwrap();
        assert_eq!(evidence(&fs), checked, "an unchanged signed edge incurred a strict read");
        fs.create_snapshot("hold").unwrap();
        assert_eq!(evidence(&fs), checked, "same parent and birth in the snapshot incurred a strict read");
        let second = vec![0x47; 128 * 1024];
        fs.write_file("/file", 0, &second).unwrap();
        fs.sync_inode(inode).unwrap();
        assert_eq!(evidence(&fs), checked + 1, "the changed live parent must be read exactly once");
        assert_eq!(fs.read_file("/file").unwrap(), second);
        assert_eq!(fs.extract_snapshot_file_from_open_pool("hold", "/file").unwrap(), first);
    }

    #[test]
    fn wide_live_projection_visits_only_edited_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(128 << 20).unwrap();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), std::slice::from_ref(&member), "tidefs", Default::default(),
                StoreOptions::default(), RootAuthenticationKey::demo_key(), policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs.enable_idle_reclaim();
            fs
        };
        let last = |fs: &LocalFileSystem| fs.filesystem.publication_chunk_evidence
            .detached_parents.edit_visits.last().copied();
        let body = |i| vec![i; 4096];
        let mut fs = open(RecoveryPolicy::default());
        fs.set_auto_commit(false).unwrap();
        fs.enable_detached_filesystem_trial(64).unwrap();
        for i in 1..=34 {
            let path = format!("/file-{i}");
            fs.create_file(&path, crate::DEFAULT_FILE_PERMISSIONS).unwrap();
            fs.write_file(&path, 0, &body(i)).unwrap();
            fs.sync_inode(fs.stat(&path).unwrap().inode_id).unwrap();
        }
        assert_eq!(fs.pool_runtime().pool().trial_file_bodies().count(), 34);
        assert_eq!(last(&fs), Some(1));
        fs.create_file("/empty", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.sync_all().unwrap();
        assert_eq!(last(&fs), Some(0));
        let original = fs.pool_runtime().pool().trial_file_bodies().find(|row| row.slot == 0).unwrap();
        fs.unlink("/file-1").unwrap();
        fs.sync_all().unwrap();
        assert_eq!(last(&fs), Some(1));
        assert!(fs.pool_runtime().pool().trial_file_body(original.key).is_none());
        fs.create_file("/replacement", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.write_file("/replacement", 0, &body(0x71)).unwrap();
        fs.sync_inode(fs.stat("/replacement").unwrap().inode_id).unwrap();
        assert_eq!(last(&fs), Some(1));
        let replaced = fs.pool_runtime().pool().trial_file_bodies().find(|row| row.slot == 0).unwrap();
        assert!(replaced.birth > original.birth);
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(last(&fs), None);
        assert!(fs.stat("/file-1").is_err());
        assert_eq!(fs.read_file("/file-34").unwrap(), body(34));
        assert_eq!(fs.read_file("/replacement").unwrap(), body(0x71));
    }

    #[test]
    fn detached_pts_file_sync_selects_snapshot_and_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(128 << 20).unwrap();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), std::slice::from_ref(&member), "tidefs", Default::default(),
                StoreOptions::default(), RootAuthenticationKey::demo_key(), policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs.enable_idle_reclaim();
            fs
        };
        let write = |fs: &mut LocalFileSystem, path: &str, data: &[u8]| {
            fs.write_file(path, 0, data).unwrap();
            let generation = fs.pool_runtime().generation();
            let inode = fs.stat(path).unwrap().inode_id;
            fs.sync_inode(inode).unwrap();
            assert_eq!(fs.pool_runtime().generation(), generation + 1, "sync of {path}");
        };
        let bodies = |fs: &LocalFileSystem| fs.pool_runtime().pool().trial_file_bodies().collect::<Vec<_>>();
        let data = vec![0x21; 128 * 1024];
        let other = vec![0x47; 128 * 1024];
        let mut fs = open(RecoveryPolicy::default());
        fs.create_file("/file", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.create_file("/other", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.sync_all().unwrap();
        fs.enable_detached_filesystem_trial(32).unwrap();
        fs.set_auto_commit(false).unwrap();
        write(&mut fs, "/file", &data);
        let allocated = bodies(&fs);
        assert_eq!(allocated.len(), 1, "normal file fsync must allocate a detached chunk");
        let first = allocated[0];
        assert_eq!(first.slot, 0);
        assert!(fs.pool_runtime().pool().raw_retirement_slots_empty(first.key));
        assert_eq!(fs.read_file("/file").unwrap(), data);
        fs.create_snapshot("hold").unwrap();
        fs.truncate_file("/file", 0).unwrap();
        fs.fsync_file("/file").unwrap();
        write(&mut fs, "/other", &other);
        assert!(bodies(&fs).iter().any(|row| row.slot == 1));
        assert!(bodies(&fs).contains(&first));
        assert_eq!(fs.extract_snapshot_file_from_open_pool("hold", "/file").unwrap(), data);
        drop(fs);
        let mut fs = open(RecoveryPolicy::default());
        assert_eq!(fs.extract_snapshot_file_from_open_pool("hold", "/file").unwrap(), data);
        assert_eq!(fs.read_file("/other").unwrap(), other);
        fs.delete_snapshot("hold").unwrap();
        assert!(!bodies(&fs).contains(&first));
        fs.set_auto_commit(false).unwrap();
        write(&mut fs, "/file", &data);
        let reissued = bodies(&fs).into_iter().find(|row| row.slot == first.slot).unwrap();
        assert!(reissued.birth > first.birth);
        assert_ne!(reissued.key, first.key);
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(fs.read_file("/file").unwrap(), data);
        assert_eq!(fs.read_file("/other").unwrap(), other);
        assert!(bodies(&fs).contains(&reissued));
    }

    #[test]
    fn detached_protection_follows_real_filesystem_snapshot_and_clone() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let key = RootAuthenticationKey::demo_key();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), std::slice::from_ref(&member), "tidefs",
                Default::default(), StoreOptions::default(), key, policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open(RecoveryPolicy::default());
        let data = vec![0xc7; 256 * 1024];
        fs.create_file("/file", crate::DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.write_file("/file", 0, &data).unwrap();
        fs.sync_all().unwrap();
        let read_manifest = |fs: &LocalFileSystem| {
            load_authenticated_runtime_manifest(fs.pool_runtime(), ROOT_DATASET_ID, key).unwrap().0.manifest
        };
        let tracked: BTreeMap<_, _> = read_manifest(&fs).manifest().entries.iter()
            .filter(|entry| entry.role == TransactionManifestObjectRole::VersionedContentChunk)
            .map(|entry| {
                let receipt = fs.pool_runtime().pool().placement_receipt_for_key(DeviceIoClass::Data, entry.object_key)
                    .unwrap().unwrap();
                (entry.object_key, PrepublicationLeaf { generation: receipt.generation, checksum: entry.checksum })
            }).collect();
        assert!(!tracked.is_empty(), "the real file must have allocated chunk objects");
        let keys: BTreeSet<_> = tracked.keys().copied().collect();
        let check = |fs: &LocalFileSystem, live: bool, retained: bool| {
            let projected = project(fs.pool_runtime(), ROOT_DATASET_ID, &[],
                &read_manifest(fs), &tracked, key, &mut ParentEvidence::default()).unwrap();
            assert_eq!(projected.live, if live { keys.clone() } else { BTreeSet::new() });
            assert_eq!(projected.retained, if retained { keys.clone() } else { BTreeSet::new() });
        };
        check(&fs, true, false);
        fs.create_snapshot("save").unwrap();
        fs.create_clone("last", "save").unwrap();
        fs.truncate_file("/file", 0).unwrap();
        fs.sync_all().unwrap();
        check(&fs, false, true);
        fs.delete_snapshot("save").unwrap();
        check(&fs, false, true);
        assert_eq!(fs.extract_snapshot_file_from_open_pool("last", "/file").unwrap(), data);

        let runtime = fs.pool_runtime();
        let source = runtime.trial_filesystem_snapshot_sources(ROOT_DATASET_ID, &[]).unwrap();
        assert_eq!(source.len(), 1);
        let mut wrong = tracked.clone();
        wrong.values_mut().next().unwrap().checksum.0 ^= 1;
        assert!(project(runtime, ROOT_DATASET_ID, &[], &read_manifest(&fs), &wrong, key, &mut ParentEvidence::default()).is_err());
        let mut stale = tracked.clone();
        stale.values_mut().next().unwrap().generation += 1;
        assert!(project(runtime, ROOT_DATASET_ID, &[], &read_manifest(&fs), &stale, key, &mut ParentEvidence::default()).is_err());
        assert!(project(runtime, ROOT_DATASET_ID, &[], &read_manifest(&fs), &tracked,
            RootAuthenticationKey::from_bytes32([19; 32]), &mut ParentEvidence::default()).is_err());

        let path = format!("{}@last", fs.mounted_dataset_path());
        let clone = runtime.dataset_catalog().lookup(&path).unwrap();
        let generation = runtime.generation();
        let before = *runtime.dataset_root(clone).unwrap();
        fs.pool_runtime_mut("stage clone deletion for trial").unwrap()
            .dataset_catalog_mut().unwrap().destroy(&path).unwrap();
        // This answer is for the proposed catalog only. Before a successful
        // publication, replay still needs the range and the selected clone.
        check(&fs, false, false);
        assert_eq!(fs.pool_runtime().generation(), generation);
        assert_eq!(fs.pool_runtime().dataset_root(clone), Some(&before));
        assert!(fs.pool_runtime().committed_dataset_catalog().snapshot().unwrap().contains(&path));
        fs.pool_runtime_mut("discard proposed clone deletion").unwrap().discard_metadata_candidate();
        check(&fs, false, true);

        fs.delete_clone("last").unwrap();
        check(&fs, false, false);
        drop(fs);
        let fs = open(RecoveryPolicy::ReadOnly);
        check(&fs, false, false);
        assert!(fs.read_file("/file").unwrap().is_empty());
    }
}
