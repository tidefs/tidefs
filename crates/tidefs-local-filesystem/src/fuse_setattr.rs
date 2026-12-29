// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! FUSE setattr dispatch handler backed by [`LocalFileSystem`].
//!
//! Provides an engine-level function (`engine_setattr`) that applies a
//! [`SetAttr`] mask to an inode's metadata fields (mode, uid, gid,
//! timestamps) through the filesystem's mutation machinery and returns
//! the updated [`InodeAttr`]. Used by the VFS engine implementation.
//!
//! Note: `FATTR_SIZE` is handled by the caller (the VFS engine) through
//! file-content manipulation (truncate/extend). This module handles only
//! metadata fields: mode, uid, gid, and timestamps.
//!
//! All functions map errors through [`SetattrDispatchError`], which carries
//! standard POSIX errno values.

use crate::{FileSystemError, LocalFileSystem};
use tidefs_types_vfs_core::{
    Errno, InodeAttr, InodeId, SetAttr, FATTR_ATIME, FATTR_ATIME_NOW, FATTR_CTIME, FATTR_GID,
    FATTR_MODE, FATTR_MTIME, FATTR_MTIME_NOW, FATTR_UID, S_IFMT,
};

// POSIX errno constants
const ENOENT: i32 = 2;
const EIO: i32 = 5;
const EPERM: i32 = 1;
const EINVAL: i32 = 22;

// ---------------------------------------------------------------------------
// Dispatch error
// ---------------------------------------------------------------------------

/// Errors that can occur during setattr dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetattrDispatchError {
    /// The mounted instance observed an uncertain root publication and must
    /// be reopened before metadata mutation.
    MutationRequiresReopen,
    /// The inode does not exist or is stale.
    NoEntry,
    /// Generic I/O error (corrupt state, object-store write failure).
    Io,
    #[allow(dead_code)] // INTENT: setattr dispatch error variants for planned FUSE setattr handler
    /// Caller lacks permission to change the requested attributes.
    PermissionDenied,
    /// Invalid combination of flags or values.
    InvalidArg,
}

impl SetattrDispatchError {
    /// Return the closest POSIX errno for this error.
    #[must_use]
    pub fn to_errno(self) -> Errno {
        match self {
            Self::MutationRequiresReopen => Errno(EIO as u16),
            Self::NoEntry => Errno(ENOENT as u16),
            Self::Io => Errno(EIO as u16),
            Self::PermissionDenied => Errno(EPERM as u16),
            Self::InvalidArg => Errno(EINVAL as u16),
        }
    }
}

impl From<&FileSystemError> for SetattrDispatchError {
    fn from(err: &FileSystemError) -> Self {
        match err {
            FileSystemError::MutationRequiresReopen { .. } => Self::MutationRequiresReopen,
            FileSystemError::NotFound { .. } => Self::NoEntry,
            FileSystemError::CorruptState { .. } => Self::Io,
            _ => Self::Io,
        }
    }
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Setattr bits that this metadata engine implementation supports.
pub(super) const METADATA_BITS: u32 = FATTR_MODE
    | FATTR_UID
    | FATTR_GID
    | FATTR_ATIME
    | FATTR_MTIME
    | FATTR_CTIME
    | FATTR_ATIME_NOW
    | FATTR_MTIME_NOW;

// ---------------------------------------------------------------------------
// Engine layer
// ---------------------------------------------------------------------------

/// Apply a [`SetAttr`] mask to an inode's metadata fields in the local
/// filesystem.
///
/// Reads the current inode record, applies the requested metadata changes
/// (mode, uid, gid, timestamps), writes the updated record back through
/// the filesystem's mutation machinery, and returns the updated [`InodeAttr`].
///
/// The following `FATTR_*` bits are supported:
///
/// - `FATTR_MODE` — file-type bits are preserved; only permission bits change.
/// - `FATTR_UID` / `FATTR_GID` — owner/group.
/// - `FATTR_ATIME` / `FATTR_MTIME` — explicit nanosecond timestamps.
/// - `FATTR_ATIME_NOW` / `FATTR_MTIME_NOW` — use the current wall clock.
/// - `FATTR_CTIME` — explicit ctime value.
///
/// Ctime is automatically advanced when any metadata field changes and no
/// explicit `FATTR_CTIME` was provided.
///
/// # Errors
///
/// Returns [`SetattrDispatchError::NoEntry`] when the inode does not exist.
/// Returns [`SetattrDispatchError::InvalidArg`] for unsupported flag bits.
/// Returns [`SetattrDispatchError::Io`] on corrupt state or store failures.
pub fn engine_setattr(
    fs: &mut LocalFileSystem,
    ino: u64,
    set: &SetAttr,
) -> Result<InodeAttr, SetattrDispatchError> {
    fs.ensure_mutation_allowed("set inode attributes")
        .map_err(|error| SetattrDispatchError::from(&error))?;
    // Inode 0 is invalid (FUSE root is ROOT_INODE_ID=1).
    if ino == 0 {
        return Err(SetattrDispatchError::NoEntry);
    }

    let inode_id = InodeId(ino);

    // Reject unsupported valid bits.
    if set.valid & !METADATA_BITS != 0 {
        return Err(SetattrDispatchError::InvalidArg);
    }

    // No-op for empty mask.
    if set.valid & METADATA_BITS == 0 {
        return crate::fuse_getattr::engine_getattr(fs, ino).map_err(|e| match e {
            crate::fuse_getattr::GetattrDispatchError::NoEntry => SetattrDispatchError::NoEntry,
            crate::fuse_getattr::GetattrDispatchError::Io => SetattrDispatchError::Io,
        });
    }

    if fs.stage_inode_attributes(inode_id, set, crate::MetadataJournal::Root)
        .map_err(|e| SetattrDispatchError::from(&e))?.is_some()
    {
        fs.commit_mutation(()).map_err(|e| SetattrDispatchError::from(&e))?;
    }
    fs.inode(inode_id).map(|row| row.to_inode_attr()).map_err(|e| SetattrDispatchError::from(&e))
}

impl crate::PoolDatasetOwner {
    // The local by-number interface only changes values. The mounted
    // interface also records explicit chmod/chown events, advances the
    // subtree revision and offers an intent. Both edit the live overlay,
    // with one capture point before replacing the row.
    pub(super) fn stage_inode_attributes(
        &mut self, id: InodeId, set: &SetAttr, journal: crate::MetadataJournal,
    ) -> crate::Result<Option<crate::IntentLogReplyState>> {
        let grouped = matches!(journal, crate::MetadataJournal::Grouped);
        let mut row = self.inode(id)?;
        let now = crate::types::current_posix_time_ns();
        let mut changed = false;
        if set.valid & FATTR_MODE != 0 {
            let mode = (row.mode & S_IFMT) | (set.mode & !S_IFMT);
            let adjust_acl = !grouped || row.mode != mode;
            changed |= row.mode != mode;
            row.mode = mode;
            const ACL: &[u8] = b"system.posix_acl_access";
            if let Some(plan) = row.xattrs.get(ACL).filter(|_| adjust_acl)
                .and_then(|bytes| tidefs_posix_acl::decode_posix_acl_xattr(bytes).ok())
                .and_then(|acl| tidefs_posix_acl::plan_posix_acl_mode_sync(&acl, mode).ok())
            {
                row.xattrs.insert(ACL.to_vec(), tidefs_posix_acl::encode_posix_acl_xattr(&plan.updated_acl));
            }
        }
        if set.valid & FATTR_UID != 0 && row.uid != set.uid {
            row.uid = set.uid;
            changed = true;
        }
        if set.valid & FATTR_GID != 0 && row.gid != set.gid {
            row.gid = set.gid;
            changed = true;
        }
        let time = &mut row.posix_time;
        for (field, value, explicit, current) in [
            (&mut time.atime_ns, set.atime_ns, FATTR_ATIME, FATTR_ATIME_NOW),
            (&mut time.mtime_ns, set.mtime_ns, FATTR_MTIME, FATTR_MTIME_NOW),
        ] {
            if set.valid & explicit != 0 && *field != value {
                *field = value;
                changed = true;
            }
            if set.valid & current != 0 && *field != now {
                *field = now;
                changed = true;
            }
        }
        let explicit_owner_or_mode = grouped && set.valid & (FATTR_MODE | FATTR_UID | FATTR_GID) != 0;
        let ctime = if set.valid & FATTR_CTIME != 0 {
            set.ctime_ns
        } else if changed || explicit_owner_or_mode {
            if grouped { now.max(time.ctime_ns.saturating_add(1)) } else { now }
        } else { time.ctime_ns };
        if !changed && ctime == time.ctime_ns { return Ok(None); }
        time.ctime_ns = ctime;
        self.begin_tracked_mutation("set inode attributes")?;
        row.metadata_version = row.metadata_version.max(self.bump_generation());
        let intent = if grouped {
            Self::advance_subtree_revision(&mut row);
            match self.metadata_setattr_group_commit_intent(&row) {
                Ok(intent) => intent,
                Err(error) => {
                    self.rollback_mutation_delta();
                    return Err(error);
                }
            }
        } else {
            crate::IntentLogReplyState::Refused
        };
        self.mark_inode_metadata_dirty(id);
        std::sync::Arc::make_mut(&mut self.filesystem.state.inodes).insert(id, row);
        self.filesystem.inode_cache.borrow_mut().invalidate(id);
        Ok(Some(intent))
    }
}
