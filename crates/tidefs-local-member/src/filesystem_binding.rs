// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Voter enrollment is selected by the same root as the filesystem. The
//! ordinary catalog reader never treats this lifecycle record as a local mount.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FilesystemBinding {
    pub dataset: DatasetId,
    pub slot: u64,
    pub seed: [u8; 32],
    pub journal: [u8; 32],
}

impl FilesystemBinding {
    fn validate(self) -> Result<(), Error> {
        if !(1..=3).contains(&self.slot) || self.seed == [0; 32] || self.journal == [0; 32] {
            return Err(Error::FilesystemBindingMismatch);
        }
        Ok(())
    }
}

/// The exact successful operation selected with the namespace. Reconstructed
/// independently from the committed journal by its owner, never from a client reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FilesystemRenameStamp {
    pub index: u64,
    pub term: u64,
    pub entry: [u8; 32],
    pub before: [u8; 32],
    pub after: [u8; 32],
}

/// Bounded projection of the successful committed prefix. Physical addresses
/// are intentionally excluded: each voter stages its own frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FilesystemApplyCursor {
    count: u64,
    index: u64,
    term: u64,
    root: [u8; 32],
    history: [u8; 32],
}

impl FilesystemApplyCursor {
    pub fn from_seed(root: [u8; 32]) -> Self {
        Self {
            count: 0,
            index: 0,
            term: 0,
            root,
            history: [0; 32],
        }
    }
    pub fn count(self) -> u64 {
        self.count
    }
    pub fn root(self) -> [u8; 32] {
        self.root
    }
    pub fn advance(self, s: FilesystemRenameStamp) -> Result<Self, Error> {
        if s.index <= self.index
            || s.term == 0
            || s.term < self.term
            || s.before != self.root
            || s.after == [0; 32]
            || s.entry == [0; 32]
        {
            return Err(Error::FilesystemBindingMismatch);
        }
        let count = self
            .count
            .checked_add(1)
            .ok_or(Error::FilesystemBindingMismatch)?;
        let mut h = blake3::Hasher::new_derive_key("TideFS canonical filesystem applied prefix");
        h.update(&self.history);
        h.update(&count.to_le_bytes());
        h.update(&s.index.to_le_bytes());
        h.update(&s.term.to_le_bytes());
        h.update(&s.entry);
        h.update(&s.before);
        h.update(&s.after);
        Ok(Self {
            count,
            index: s.index,
            term: s.term,
            root: s.after,
            history: *h.finalize().as_bytes(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Enrollment {
    pub(super) binding: FilesystemBinding,
    cursor: FilesystemApplyCursor,
}

impl Enrollment {
    fn initial(binding: FilesystemBinding) -> Self {
        Self {
            binding,
            cursor: FilesystemApplyCursor::from_seed(binding.seed),
        }
    }
    pub(super) fn advance(self, stamp: FilesystemRenameStamp) -> Result<Self, Error> {
        Ok(Self {
            cursor: self.cursor.advance(stamp)?,
            ..self
        })
    }
    pub(super) fn encode(self) -> Result<Vec<u8>, Error> {
        self.binding.validate()?;
        let mut row = [0; 176];
        row[..16].copy_from_slice(&self.binding.dataset.0);
        row[16..24].copy_from_slice(&self.binding.slot.to_le_bytes());
        row[24..56].copy_from_slice(&self.binding.seed);
        row[56..88].copy_from_slice(&self.binding.journal);
        row[88..96].copy_from_slice(&self.cursor.count.to_le_bytes());
        row[96..104].copy_from_slice(&self.cursor.index.to_le_bytes());
        row[104..112].copy_from_slice(&self.cursor.term.to_le_bytes());
        row[112..144].copy_from_slice(&self.cursor.root);
        row[144..176].copy_from_slice(&self.cursor.history);
        Tree::FilesystemBinding.encode(&row)
    }
    fn check(self, view: &PoolView<'_>) -> Result<(), Error> {
        if view.filesystem_binding != Some(self)
            || view.filesystem_logical_root(self.binding.dataset)? != self.cursor.root
        {
            return Err(Error::FilesystemBindingMismatch);
        }
        Ok(())
    }
    pub(super) fn checked_view(self, reader: &MemberReader) -> Result<PoolView<'_>, Error> {
        let (_, view, _) = reader.inspect_catalog(0.into(), CatalogUse::VerifyFilesystemBinding)?;
        self.check(&view)?;
        Ok(view)
    }
}

pub(super) fn read(bytes: &[u8]) -> Result<Option<Enrollment>, Error> {
    if bytes.get(10..12) != Some(&(Tree::FilesystemBinding as u16).to_le_bytes()) {
        return Ok(None);
    }
    let mut rows = Tree::FilesystemBinding.rows(bytes)?;
    let row = rows.next().ok_or(Error::InvalidLeaf)?;
    if rows.next().is_some() {
        return Err(Error::InvalidLeaf);
    }
    let binding = FilesystemBinding {
        dataset: DatasetId(row[..16].try_into().unwrap()),
        slot: u64_at(row, 16),
        seed: row[24..56].try_into().unwrap(),
        journal: row[56..88].try_into().unwrap(),
    };
    binding.validate()?;
    let cursor = FilesystemApplyCursor {
        count: u64_at(row, 88),
        index: u64_at(row, 96),
        term: u64_at(row, 104),
        root: row[112..144].try_into().unwrap(),
        history: row[144..176].try_into().unwrap(),
    };
    if (cursor.count == 0 && cursor != FilesystemApplyCursor::from_seed(binding.seed))
        || (cursor.count != 0
            && (cursor.index < cursor.count
                || cursor.term == 0
                || cursor.root == [0; 32]
                || cursor.history == [0; 32]))
    {
        return Err(Error::FilesystemBindingMismatch);
    }
    Ok(Some(Enrollment { binding, cursor }))
}

pub(super) fn verify_root(
    member: &MemberReader,
    root: RecoveredRoot,
    catalog: &Catalog,
    retired: &Retirements,
    prior: Option<&PoolView<'_>>,
    selected: Enrollment,
) -> Result<(), Error> {
    let binding = selected.binding;
    if member.format() != crate::MemberFormat::AppendOnly
        || !retired.is_empty()
        || catalog.len() != 1
        || !matches!(
            catalog.get(&binding.dataset.0),
            Some(Dataset::Filesystem(_))
        )
        || prior.is_some_and(|v| {
            if !v.snapshots.is_empty() {
                return true;
            }
            let catalog_changed = v.root.roots.catalog != root.roots.catalog;
            let Some(old) = v.filesystem_binding else {
                return selected != Enrollment::initial(binding) || catalog_changed;
            };
            if old.binding != binding {
                return true;
            }
            if old == selected {
                return catalog_changed || v.root.roots.lifecycle != root.roots.lifecycle;
            }
            !catalog_changed
                || old.cursor.count.checked_add(1) != Some(selected.cursor.count)
                || old.cursor.index >= selected.cursor.index
                || old.cursor.term > selected.cursor.term
        })
    {
        return Err(Error::FilesystemBindingMismatch);
    }
    Ok(())
}

impl MemberReader {
    /// Offline access for filesystem seed and enrollment inspection. Linux
    /// block members require a local exclusive kernel claim even for reads.
    pub fn open_filesystem_member(path: &Path, member: MemberIdentity) -> Result<Self, Error> {
        Self::open_filesystem_custody(path, member, false)
    }

    fn open_filesystem_custody(
        path: &Path,
        member: MemberIdentity,
        writer: bool,
    ) -> Result<Self, Error> {
        #[cfg(target_os = "linux")]
        let reader = crate::filesystem_block::open(path, member, writer)?;
        #[cfg(not(target_os = "linux"))]
        let reader = Self::open_locked(path, member, writer)?;
        if writer {
            reader.file.sync_all()?;
        }
        Ok(reader)
    }

    /// Verify the selected binding and logical root without granting access to
    /// contents. The returned cursor is a claim to compare with the journal.
    pub fn inspect_filesystem_binding(
        &self,
        expected: FilesystemBinding,
    ) -> Result<(RootStamp, FilesystemApplyCursor), Error> {
        let (_, view, _) = self.inspect_catalog(0.into(), CatalogUse::VerifyFilesystemBinding)?;
        let selected = view
            .filesystem_binding
            .ok_or(Error::FilesystemBindingMismatch)?;
        if selected.binding != expected {
            return Err(Error::FilesystemBindingMismatch);
        }
        selected.check(&view)?;
        Ok((view.stamp(), selected.cursor))
    }

    /// Enrollment readback additionally requires a fully mirrored genesis.
    pub fn verify_filesystem_binding(
        &self,
        expected: FilesystemBinding,
    ) -> Result<RootStamp, Error> {
        let view = Enrollment::initial(expected).checked_view(self)?;
        if view.missing_root_copies() != Some(0) {
            return Err(Error::FilesystemBindingMismatch);
        }
        Ok(view.stamp())
    }
}

impl LocalPool {
    /// Verify the seed and acquire exclusive custody before creating the
    /// journal. The callback must return its durable, locked identity.
    pub fn bind_filesystem<T>(
        path: &Path,
        member: MemberIdentity,
        dataset: DatasetId,
        slot: u64,
        seed: [u8; 32],
        create_journal: impl FnOnce() -> std::io::Result<(T, [u8; 32])>,
    ) -> Result<(RootStamp, T), Error> {
        if !(1..=3).contains(&slot) || seed == [0; 32] {
            return Err(Error::FilesystemBindingMismatch);
        }
        let reader = MemberReader::open_filesystem_custody(path, member, true)?;
        let (pending, ()) = PendingTakeover::inspect_member(reader, 0.into(), |v| {
            if v.verified_filesystem_seed(dataset)? != seed {
                return Err(Error::FilesystemBindingMismatch);
            }
            Ok(())
        })?;
        let (mut owner, (journal, identity)) = pending.finish(
            2,
            || create_journal().map_err(Error::from),
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let binding = FilesystemBinding {
            dataset,
            slot,
            seed,
            journal: identity,
        };
        let generation = owner.revision()?;
        owner.reserve(2)?;
        let catalog = owner.member.head.ok_or(Error::NoPublishedRoot)?.1.catalog;
        let leaf = Enrollment::initial(binding).encode()?;
        let lifecycle = owner
            .member
            .persist_frame(PoolTree::Lifecycle.key(member.pool, generation), &leaf)?;
        let published = owner.publish_trees(catalog, lifecycle, generation)?;
        let selected = owner.member.reader().verify_filesystem_binding(binding)?;
        published.confirm_exact(selected)?;
        Ok((selected, journal))
    }
}

/// Byte edits of an existing inode, bounded by the flat canonical frame.
#[derive(Clone, Copy)]
pub enum FileEdit<'a> {
    Write { offset: u64, bytes: &'a [u8] },
    Resize { size: u64 },
}

/// Exclusive voter-local mutation port. Ordinary import cannot construct it.
/// Its caller owns the verified journal and supplies the expected committed
/// projection before any takeover publication or descriptor repair.
pub struct FilesystemVoterMember {
    owner: Option<FilesystemOwner>,
    selected: Enrollment,
}

enum FilesystemOwner {
    Pending(Box<PendingTakeover>),
    Active(Box<LocalPool>),
}

impl FilesystemVoterMember {
    pub fn open(
        path: &Path,
        member: MemberIdentity,
        expected: FilesystemBinding,
        prefix: impl FnOnce(u64) -> Result<FilesystemApplyCursor, Error>,
    ) -> Result<Self, Error> {
        let reader = MemberReader::open_filesystem_custody(path, member, true)?;
        let (pending, selected) = PendingTakeover::inspect_using(
            reader,
            0.into(),
            CatalogUse::VerifyFilesystemBinding,
            |view| {
                let selected = view
                    .filesystem_binding
                    .ok_or(Error::FilesystemBindingMismatch)?;
                if selected.binding != expected || selected.cursor != prefix(selected.cursor.count)?
                {
                    return Err(Error::FilesystemBindingMismatch);
                }
                selected.check(view)?;
                Ok(selected)
            },
        )?;
        #[cfg(target_os = "linux")]
        let pending = {
            use std::os::unix::fs::FileTypeExt;
            let mut pending = pending;
            if pending.member.file.metadata()?.file_type().is_block_device() {
                // The exact journal prefix has matched. Scan under the same
                // claim before replay or service. No append, descriptor repair
                // or mode change can happen to this pending owner before
                // finish consumes it. Observations only hold shared borrows.
                pending.raw_filesystem_frontier = Some(super::append_frontier(
                    &pending.member, pending.first_free,
                )?);
            }
            pending
        };
        Ok(Self {
            owner: Some(FilesystemOwner::Pending(Box::new(pending))),
            selected,
        })
    }

    pub fn cursor(&self) -> FilesystemApplyCursor {
        self.selected.cursor
    }

    /// Before listening, repair an incomplete selected publication only after
    /// proving that the exact selected cursor is the final replay result.
    /// A sound cold open without a pending rename does not rotate a root.
    pub fn finish_replay(&mut self, expected: FilesystemApplyCursor) -> Result<(), Error> {
        if self.cursor() != expected {
            return Err(Error::FilesystemBindingMismatch);
        }
        let owner = self
            .owner
            .as_ref()
            .ok_or(Error::FilesystemBindingMismatch)?;
        let repair =
            matches!(owner, FilesystemOwner::Pending(p) if p.scanned.missing_copies() != Some(0));
        if repair {
            let owner = self.take_owner()?;
            let view = self.selected.checked_view(owner.member.reader())?;
            if view.missing_root_copies() != Some(0) {
                return Err(Error::AmbiguousRoots);
            }
            self.owner = Some(FilesystemOwner::Active(owner));
        }
        Ok(())
    }

    fn take_owner(&mut self) -> Result<Box<LocalPool>, Error> {
        match self.owner.take().ok_or(Error::FilesystemBindingMismatch)? {
            FilesystemOwner::Pending(pending) => {
                let (owner, ()) =
                    pending.finish(0, || Ok(()), JoinedMember::new, JoinedMember::publish_root)?;
                Ok(Box::new(owner))
            }
            FilesystemOwner::Active(owner) => Ok(owner),
        }
    }

    /// Apply a first-time successful rename already authorized by consensus.
    /// A replay caller verifies its committed prefix and skips earlier stamps.
    pub fn apply_committed_rename(
        &mut self,
        stamp: FilesystemRenameStamp,
        from: &[u8],
        to: &[u8],
        mode: RenameMode,
    ) -> Result<RootStamp, Error> {
        let next = self.selected.advance(stamp)?;
        let reader = self.reader()?;
        let view = self.selected.checked_view(reader)?;
        if view.rename_root(self.selected.binding.dataset, from, to, mode)? != Some(stamp.after) {
            return Err(Error::FilesystemBindingMismatch);
        }
        self.publish_committed_edit(next, |owner, selected| {
            owner.publish_committed_rename(selected, stamp, from, to, mode)
        })
    }

    fn publish_committed_edit(
        &mut self,
        next: Enrollment,
        publish: impl FnOnce(&mut LocalPool, Enrollment) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let mut owner = self.take_owner()?;
        let result = (|| {
            let stamp = publish(&mut owner, self.selected)?;
            let view = next.checked_view(owner.member.reader())?;
            stamp.confirm_exact(view.stamp())?;
            if view.missing_root_copies() != Some(0) {
                return Err(Error::AmbiguousRoots);
            }
            Ok(stamp)
        })();
        match result {
            Ok(stamp) => {
                self.selected = next;
                self.owner = Some(FilesystemOwner::Active(owner));
                Ok(stamp)
            }
            Err(e) => {
                owner.member.fence();
                Err(e)
            }
        }
    }

    pub fn plan_committed_file_edit(
        &self,
        inode: std::num::NonZeroU64,
        edit: FileEdit<'_>,
    ) -> Result<[u8; 32], Error> {
        self.selected
            .checked_view(self.reader()?)?
            .plan_file_edit(self.selected.binding.dataset, inode, edit)
            .map(|p| p.0)
    }

    pub fn apply_committed_file_edit(
        &mut self,
        stamp: FilesystemRenameStamp,
        inode: std::num::NonZeroU64,
        edit: FileEdit<'_>,
    ) -> Result<RootStamp, Error> {
        let next = self.selected.advance(stamp)?;
        let (after, contents) = self.selected.checked_view(self.reader()?)?.plan_file_edit(
            self.selected.binding.dataset,
            inode,
            edit,
        )?;
        if after != stamp.after {
            return Err(Error::FilesystemBindingMismatch);
        }
        self.publish_committed_edit(next, |owner, selected| {
            owner.publish_file_edit(selected, stamp, inode, &contents)
        })
    }

    fn reader(&self) -> Result<&MemberReader, Error> {
        let reader = match self
            .owner
            .as_ref()
            .ok_or(Error::FilesystemBindingMismatch)?
        {
            FilesystemOwner::Pending(pending) => &pending.member,
            FilesystemOwner::Active(owner) => {
                owner.member.require_writer()?;
                owner.member.reader()
            }
        };
        Ok(reader)
    }

    /// Compute the logical successor without staging or publishing any frame.
    pub fn plan_committed_rename(
        &self,
        from: &[u8],
        to: &[u8],
        mode: RenameMode,
    ) -> Result<Option<[u8; 32]>, Error> {
        self.selected.checked_view(self.reader()?)?.rename_root(
            self.selected.binding.dataset,
            from,
            to,
            mode,
        )
    }

    pub fn verify_selected(&self) -> Result<(), Error> {
        self.selected.checked_view(self.reader()?).map(|_| ())
    }

    pub fn entries(&self) -> Result<DirectoryEntries, Error> {
        self.selected
            .checked_view(self.reader()?)?
            .voter_entries(self.selected.binding.dataset)
    }

    pub fn lookup(&self, name: &[u8]) -> Result<Option<NamedFile>, Error> {
        self.selected
            .checked_view(self.reader()?)?
            .voter_lookup(self.selected.binding.dataset, name)
    }

    pub fn read_inode(
        &self,
        inode: std::num::NonZeroU64,
        offset: u64,
        size: u32,
    ) -> Result<Option<(NamedFile, Vec<u8>)>, Error> {
        self.selected.checked_view(self.reader()?)?.voter_inode(
            self.selected.binding.dataset,
            inode,
            offset,
            size,
        )
    }

    pub fn read(&self, name: &[u8]) -> Result<Vec<u8>, Error> {
        self.selected
            .checked_view(self.reader()?)?
            .read_named_file(self.selected.binding.dataset, name)
    }
}
