// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Replay one reserved-log rename within the root directory of one dataset.
use crate::namespace::rename::{self, RenameAt2Flags};
use crate::{FileSystemError, LocalFileSystem, NodeKind, Result};
use tidefs_pool_runtime::ReservedIntentReplay;

const MAGIC: &[u8; 8] = b"TFSIRN01";
const HEADER: usize = 8 + 9 * 8 + 2;

pub(super) struct ReplayRename {
    pub(super) cut: ReservedIntentReplay,
    pub(super) parent_time: i64,
    pub(super) source_ctime: i64,
}

fn refuse(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

fn root_name(name: &str) -> bool {
    (1..=255).contains(&name.len()) && !name.contains(['/', '\0']) && !matches!(name, "." | "..")
}

struct Rename<'a> {
    old: &'a str,
    new: &'a str,
    expected: [u64; 7],
    parent_time: i64,
    source_ctime: i64,
}

impl<'a> Rename<'a> {
    fn decode(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() < HEADER || &bytes[..8] != MAGIC {
            return Err(refuse("invalid reserved rename record"));
        }
        let old_len = bytes[80] as usize;
        let new_len = bytes[81] as usize;
        if bytes.len() != HEADER + old_len + new_len {
            return Err(refuse("reserved rename name lengths disagree"));
        }
        let old = std::str::from_utf8(&bytes[HEADER..HEADER + old_len]).map_err(|_| refuse("reserved rename source is not UTF-8"))?;
        let new = std::str::from_utf8(&bytes[HEADER + old_len..]).map_err(|_| refuse("reserved rename destination is not UTF-8"))?;
        if !root_name(old) || !root_name(new) || old == new {
            return Err(refuse("reserved rename needs two distinct root names"));
        }
        let expected = std::array::from_fn(|i| u64::from_le_bytes(bytes[8 + 8*i..16 + 8*i].try_into().unwrap()));
        let parent_time = i64::from_le_bytes(bytes[64..72].try_into().unwrap());
        let source_ctime = i64::from_le_bytes(bytes[72..80].try_into().unwrap());
        Ok(Self { old, new, expected, parent_time, source_ctime })
    }
}

impl LocalFileSystem {
    /// Replay from a quiescent owner, before exposing a mount. Only one
    /// uncovered rename is supported; an already selected cut is a no-op.
    #[doc(hidden)]
    pub fn replay_reserved_root_rename(&mut self, birth: u64) -> Result<bool> {
        self.ensure_mutation_allowed("replay reserved rename")?;
        if self.store.pool().is_read_only() {
            return Err(refuse("reserved rename replay requires the writable owner"));
        }
        if let Some(reason) = self.mounted_mutation_quiescence_failure() { return Err(refuse(reason)); }
        let id = self.filesystem.state.dataset_id();
        let Some((cut, bytes)) = self.store.open_reserved_intent_log(id, birth)?.prepare_single_replay()? else {
            return Ok(false);
        };
        let record = Rename::decode(&bytes)?;
        let old = format!("/{}", record.old);
        let new = format!("/{}", record.new);
        let (expected, parent_time, source_ctime) = self.reserved_rename_predecessor(&old, &new)?;
        // Current wall time is not a replay precondition. Only the original
        // inode timestamp floors matter; the captured times are the result.
        if expected != record.expected || record.parent_time < parent_time || record.source_ctime < source_ctime {
            return Err(refuse("reserved rename operands differ from the selected predecessor"));
        }
        let replay = ReplayRename { cut, parent_time: record.parent_time, source_ctime: record.source_ctime };
        self.renameat2_inner(&old, &new, RenameAt2Flags::NOREPLACE, None, Some(replay))?;
        Ok(true)
    }

    fn reserved_rename_predecessor(&self, old: &str, new: &str) -> Result<([u64; 7], i64, i64)> {
        let state = &self.filesystem.state;
        let pre = rename::pre_check(&state.inodes, &state.directories, old, new, RenameAt2Flags::NOREPLACE)?;
        if pre.is_same || pre.old_parent_id != pre.new_parent_id || pre.new_entry.is_some()
            || pre.old_entry.kind() != NodeKind::File
        {
            return Err(refuse("reserved rename needs an absent target and one regular file"));
        }
        let parent = state.inodes.get(&pre.old_parent_id).ok_or(refuse("reserved rename parent inode is absent"))?;
        let source = state.inodes.get(&pre.old_entry.inode_id).ok_or(refuse("reserved rename source inode is absent"))?;
        let parent_time = parent.posix_time.mtime_ns.max(parent.posix_time.ctime_ns).saturating_add(1);
        let source_ctime = source.posix_time.ctime_ns.saturating_add(1);
        Ok(([
            parent.inode_id.get(), parent.generation.0, parent.dir_rev, source.inode_id.get(),
            source.generation.0, source.metadata_version, source.data_version,
        ], parent_time, source_ctime))
    }

    pub(super) fn commit_reserved_rename(&mut self, cut: ReservedIntentReplay) -> Result<()> {
        let _ = self.record_mutation_commit_group_write(0);
        let result = self.do_commit_with_intent_coverage(false, Some(cut));
        if let Err(error) = result {
            if !self.mutation_requires_reopen() { self.rollback_mutation_delta(); }
            // Commit-group/queue side effects may have started. Do not retry
            // on a previously used owner, even if the old root is still live.
            self.arm_mutation_reopen_fence();
            return Err(error);
        }
        self.finish_mounted_sync()
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(super) mod tests {
    use super::*;
    use crate::{PoolRedundancyPolicy, RecoveryPolicy, RootAuthenticationKey, StoreOptions};
    use std::{cell::Cell, fs, path::PathBuf};

    thread_local! {
        static INTERRUPT_AFTER_SELECTION: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub(crate) fn interrupt_at_selection(after: bool) {
        if INTERRUPT_AFTER_SELECTION.get() == Some(after) {
            eprintln!("reserved rename process death: after-selection={after}");
            // No destructors and no fixture or filesystem cleanup in this owner.
            std::process::abort();
        }
    }

    #[test]
    #[ignore = "fixture for reserved-geometry.py; takes only the scratch image it created"]
    fn replay_rename_fixture() {
        let root = PathBuf::from(std::env::var_os("TIDEFS_QA_INTENT_MEDIA").unwrap());
        let member = root.join("member.img");
        assert_eq!(member.canonicalize().unwrap(), member);
        assert!(member.metadata().unwrap().is_file());
        assert_ne!(fs::read_link("/proc/self/ns/mnt").unwrap(), fs::read_link("/proc/1/ns/mnt").unwrap());
        let name = std::env::var("TIDEFS_QA_INTENT_POOL").unwrap();
        assert!(name.starts_with("qaintent"));
        let mode = std::env::var("TIDEFS_QA_INTENT_REPLAY").unwrap();
        let metadata = root.join("replay-metadata");
        fs::create_dir_all(&metadata).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata, std::slice::from_ref(&member), &name, PoolRedundancyPolicy::replicated(1),
            StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
        ).unwrap();
        fs.stop_background_scheduler();
        let id = fs.filesystem.state.dataset_id();
        let (_, _, _, birth, _, _) = fs.store.dataset_catalog().get_by_id(&id).unwrap();
        // The geometry fixture marks the raw arena. Give only the three
        // sectors this activation trial needs a verified virgin state.
        let prepare = |fs: &mut LocalFileSystem, id, birth| {
            let (_, extent_len) = fs.store.pool().reserved_intent_member().unwrap();
            fs.store.bind_reserved_intent_extent(id, birth, 0, extent_len).unwrap();
            for offset in [0, 4096, 8192] {
                fs.store.write_sync_reserved_intent(id, birth, offset, &[0; 4096]).unwrap();
            }
        };
        match mode.as_str() {
            "initialize" | "activate-child" => {
                let (id, birth) = if mode == "activate-child" {
                    let id = fs.store.dataset_catalog().mount_lookup("alpha").unwrap();
                    let (_, _, _, birth, _, _) = fs.store.dataset_catalog().get_by_id(&id).unwrap();
                    (id, birth)
                } else {
                    (id, birth)
                };
                prepare(&mut fs, id, birth);
                fs.store.activate_reserved_intent_for_test(id, birth).unwrap();
                if mode == "activate-child" {
                    assert_eq!(fs.store.open_reserved_intent_log(id, birth).unwrap().append(b"uncovered child record").unwrap(), 1);
                }
            }
            "reserve-fresh" => prepare(&mut fs, id, birth),
            "activate-fresh" => {
                fs.store.activate_reserved_intent_for_test(id, birth).unwrap();
                assert_eq!(fs.store.open_reserved_intent_log(id, birth).unwrap().selected_records(), 0);
                println!("selected fresh log activation with both verified genesis heads");
            }
            "check-inactive" => {
                let image = std::fs::read(&member).unwrap();
                let result = fs.store.open_reserved_intent_log(id, birth);
                assert!(matches!(result, Err(tidefs_pool_runtime::PoolRuntimeError::InvalidFilesystem(
                    "reserved intent log has no selected activation"
                ))));
                assert_eq!(std::fs::read(&member).unwrap(), image);
            }
            "check-active" => {
                assert_eq!(fs.store.open_reserved_intent_log(id, birth).unwrap().selected_records(), 0);
            }
            "foreign-second-head" | "occupied-first-record" => {
                let offset = if mode == "foreign-second-head" { 4096 } else { 8192 };
                fs.store.write_sync_reserved_intent(id, birth, offset, b"not virgin").unwrap();
            }
            "activation-refused" => {
                let image = std::fs::read(&member).unwrap();
                assert!(fs.store.activate_reserved_intent_for_test(id, birth).is_err());
                assert_eq!(std::fs::read(&member).unwrap(), image);
            }
            "activation-genesis-error" | "activation-selector-error" | "activation-root-error" => {
                let generation = fs.store.generation();
                let arm = root.join("genesis.armed");
                if mode != "activation-root-error" {
                    assert_eq!(std::env::var_os("TIDEFS_QA_INTENT_ARM").as_deref(), Some(arm.as_os_str()));
                    std::fs::File::create_new(&arm).unwrap();
                } else {
                    fs.store.fail_next_root_sync_for_test(std::io::Error::other("activation outcome uncertain"));
                }
                use tidefs_pool_runtime::PoolRuntimeError;
                use tidefs_local_object_store::StoreError;
                let result = fs.store.activate_reserved_intent_for_test(id, birth);
                let expected = match &result {
                    Err(PoolRuntimeError::Store(StoreError::Io { source, .. })) =>
                        mode == "activation-genesis-error" && source.kind() == std::io::ErrorKind::WriteZero,
                    Err(PoolRuntimeError::PublicationOutcomeUncertain(StoreError::Io { operation, source, .. })) =>
                        (mode == "activation-selector-error" && *operation == "publish raw receipt selector" && source.raw_os_error() == Some(5))
                        || (mode == "activation-root-error" && source.to_string().contains("activation outcome uncertain")),
                    _ => false,
                };
                assert!(expected, "unexpected activation result: {result:?}");
                assert!(!arm.exists());
                assert_eq!(fs.store.generation(), generation);
                let image = std::fs::read(&member).unwrap();
                assert!(matches!(fs.store.activate_reserved_intent_for_test(id, birth),
                    Err(tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen)));
                assert_eq!(std::fs::read(&member).unwrap(), image);
                println!("{mode}: original owner fenced; retry changed no bytes");
            }
            "erase-head" => {
                fs.store.write_sync_reserved_intent(id, birth, 0, &[0; 4096]).unwrap();
            }
            "stage" | "mismatch" => {
                prepare(&mut fs, id, birth);
                fs.store.activate_reserved_intent_for_test(id, birth).unwrap();
                let mut genesis = [0; 4096];
                fs.store.read_reserved_intent(id, birth, 0, &mut genesis).unwrap();
                std::fs::write(root.join("genesis-head"), genesis).unwrap();
                std::fs::write(root.join("before-selection"), fs.store.generation().to_le_bytes()).unwrap();
                let (mut expected, parent_time, source_ctime) = fs.reserved_rename_predecessor("/file", "/replayed").unwrap();
                if mode == "mismatch" { expected[5] ^= 1; }
                let mut record = MAGIC.to_vec();
                for word in expected { record.extend_from_slice(&word.to_le_bytes()); }
                record.extend_from_slice(&parent_time.to_le_bytes());
                record.extend_from_slice(&source_ctime.to_le_bytes());
                record.extend_from_slice(&[4, 8]);
                record.extend_from_slice(b"filereplayed");
                assert_eq!(fs.store.open_reserved_intent_log(id, birth).unwrap().append(&record).unwrap(), 1);
                assert_eq!(fs.stat("/file").unwrap().inode_id.get(), expected[3]);
                assert!(fs.lookup("/replayed").is_err());
                println!("{mode}: selected the intent head without changing namespace");
            }
            "refuse" => {
                let selected = fs.store.generation();
                let image = std::fs::read(&member).unwrap();
                assert!(matches!(fs.replay_reserved_root_rename(birth), Err(FileSystemError::CorruptState {
                    reason: "reserved rename operands differ from the selected predecessor"
                })));
                assert_eq!(fs.store.generation(), selected);
                assert!(fs.lookup("/file").is_ok() && fs.lookup("/replayed").is_err());
                assert_eq!(std::fs::read(&member).unwrap(), image);
                println!("refused stale operation operands before mutation");
            }
            "die-before-selection" | "die-after-selection" => {
                assert!(fs.lookup("/file").is_ok() && fs.lookup("/replayed").is_err());
                INTERRUPT_AFTER_SELECTION.set(Some(mode == "die-after-selection"));
                let result = fs.replay_reserved_root_rename(birth);
                panic!("replay returned before process death: {result:?}");
            }
            "uncertain" | "selector-prefix-eio" | "selector-full-eio" => {
                let selected = fs.store.generation();
                let arm = root.join("selector.armed");
                if mode == "uncertain" {
                    fs.store.fail_next_root_sync_for_test(std::io::Error::other("reserved rename sync fault"));
                } else {
                    assert_eq!(std::env::var_os("TIDEFS_QA_INTENT_ARM").as_deref(), Some(arm.as_os_str()));
                    std::fs::File::create_new(&arm).unwrap();
                }
                let result = fs.replay_reserved_root_rename(birth);
                assert!(matches!(&result,
                    Err(FileSystemError::PublishOutcomeUncertain {
                        source: tidefs_local_object_store::StoreError::Io { operation, source, .. }, ..
                    }) if if mode == "uncertain" { source.to_string().contains("reserved rename sync fault") }
                        else { *operation == "publish raw receipt selector" && source.raw_os_error() == Some(5) }),
                    "wrong publication result: {result:?}");
                assert!(!arm.exists());
                assert_eq!(fs.store.generation(), selected);
                assert!(fs.mutation_requires_reopen());
                let image = std::fs::read(&member).unwrap();
                assert!(matches!(fs.replay_reserved_root_rename(birth),
                    Err(FileSystemError::MutationRequiresReopen { .. })));
                assert_eq!(std::fs::read(&member).unwrap(), image);
                println!("reported uncertain selection and fenced same-owner retry");
            }
            "restore-genesis" => {
                let genesis = std::fs::read(root.join("genesis-head")).unwrap();
                fs.store.write_sync_reserved_intent(id, birth, 0, &genesis).unwrap();
            }
            "refuse-old-head" => {
                let image = std::fs::read(&member).unwrap();
                assert!(fs.lookup("/file").is_err() && fs.lookup("/replayed").is_ok());
                assert!(matches!(fs.replay_reserved_root_rename(birth),
                    Err(FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::CorruptRoot(
                        "reserved intent heads precede selected Pool coverage"
                    )))));
                assert_eq!(std::fs::read(&member).unwrap(), image);
                println!("refused valid head older than canonical coverage without writes");
            }
            "replay" => {
                let source = fs.stat("/file").unwrap();
                let parent = fs.stat("/").unwrap();
                let selected = fs.store.generation();
                let before = std::fs::read(root.join("before-selection")).unwrap();
                assert_eq!(selected, u64::from_le_bytes(before.try_into().unwrap()));
                assert!(fs.replay_reserved_root_rename(birth).unwrap());
                assert_eq!(fs.store.generation(), selected + 1);
                let result = fs.stat("/replayed").unwrap();
                assert_eq!(result.inode_id, source.inode_id);
                assert_eq!(result.data_version, source.data_version);
                assert_eq!(result.posix_time.ctime_ns, source.posix_time.ctime_ns + 1);
                assert_eq!(fs.stat("/").unwrap().posix_time.mtime_ns,
                    parent.posix_time.mtime_ns.max(parent.posix_time.ctime_ns) + 1);
                assert!(fs.lookup("/file").is_err());
                println!("selected exact rename and coverage in one Pool generation");
            }
            "covered" => {
                let image = std::fs::read(&member).unwrap();
                let selected = fs.store.generation();
                let before = std::fs::read(root.join("before-selection")).unwrap();
                assert_eq!(selected, u64::from_le_bytes(before.try_into().unwrap()) + 1);
                assert!(!fs.replay_reserved_root_rename(birth).unwrap());
                assert_eq!(fs.store.generation(), selected);
                assert!(fs.lookup("/file").is_err() && fs.lookup("/replayed").is_ok());
                assert_eq!(std::fs::read(&member).unwrap(), image);
                println!("cold reopen skipped the covered record without writes");
            }
            _ => panic!("unknown reserved rename fixture mode"),
        }
        // Observe the specific published cut, not incidental Drop maintenance.
        fs.arm_mutation_reopen_fence();
    }
}
