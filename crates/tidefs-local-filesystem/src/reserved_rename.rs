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
        let decode = |bytes| std::str::from_utf8(bytes).map_err(|_| refuse("reserved rename name is not UTF-8"));
        let old = decode(&bytes[HEADER..HEADER + old_len])?;
        let new = decode(&bytes[HEADER + old_len..])?;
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
        let parent = &state.inodes[&pre.old_parent_id];
        let source = state.inodes.get(&pre.old_entry.inode_id).ok_or(refuse("reserved rename source inode is absent"))?;
        let parent_time = parent.posix_time.mtime_ns.max(parent.posix_time.ctime_ns).saturating_add(1);
        let source_ctime = source.posix_time.ctime_ns.saturating_add(1);
        Ok(([
            parent.inode_id.get(), parent.generation, parent.dir_rev, source.inode_id.get(),
            source.generation, source.metadata_version, source.data_version,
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
