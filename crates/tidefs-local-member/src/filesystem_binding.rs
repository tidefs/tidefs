// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Voter enrollment is selected by the same root as the filesystem. The
//! ordinary catalog reader never treats this lifecycle record as a local mount.
use super::*;
use crate::filesystem_window::Window;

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
        Tree::FilesystemWindowBinding.encode(&row)
    }
    fn check(self, view: &PoolView<'_>) -> Result<(), Error> {
        if view.filesystem_binding != Some(self)
            || view.filesystem_logical_root(self.binding.dataset)? != self.cursor.root
        {
            return Err(Error::FilesystemBindingMismatch);
        }
        Ok(())
    }

    // Publication checks the held enrollment before staging and the new
    // enrollment after both writes. Neither can reuse an earlier walk.
    fn walk<'a>(
        &self,
        reader: &'a MemberReader,
        check: VoterCheck<'_>,
    ) -> Result<PoolView<'a>, Error> {
        let (view, _) =
            reader.walk_for(&reader.retained_roots(0)?, WalkGoal::Voter(self, check))?;
        Ok(view)
    }

    pub(super) fn checked_view<'a>(&self, reader: &'a MemberReader) -> Result<PoolView<'a>, Error> {
        self.walk(reader, VoterCheck::Observe(None))
    }
}

pub(super) fn read(bytes: &[u8]) -> Result<Option<Enrollment>, Error> {
    if bytes.get(10..12) == Some(&(Tree::FilesystemBinding as u16).to_le_bytes()) {
        return Err(Error::UnsupportedBacking);
    }
    if bytes.get(10..12) != Some(&(Tree::FilesystemWindowBinding as u16).to_le_bytes()) {
        return Ok(None);
    }
    let mut rows = Tree::FilesystemWindowBinding.rows(bytes)?;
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
    if !member.format().supports_filesystem_voter()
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
        Window::read(self, selected.binding, view.first_free)?;
        Ok((view.stamp(), selected.cursor))
    }

    /// Enrollment readback additionally requires a fully mirrored genesis.
    pub fn verify_filesystem_binding(
        &self,
        expected: FilesystemBinding,
    ) -> Result<RootStamp, Error> {
        let (_, view, _) = self.inspect_catalog(0.into(), CatalogUse::VerifyFilesystemBinding)?;
        Enrollment::initial(expected).check(&view)?;
        if view.missing_root_copies() != Some(0) {
            return Err(Error::FilesystemBindingMismatch);
        }
        Window::read(self, expected, view.first_free)?;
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
        // The two enrollment dependencies are the last unguarded appends.
        // Publish the window bound before the first root that requires it.
        Window::initialize(owner.member.reader(), binding, owner.member.next + 2 * BLOCK)?;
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
    barrier: std::sync::Mutex<Option<BarrierReceipt>>,
}

// One local receipt for a verified retained graph. It retains only locators,
// never member bytes, and never authorizes a client or a particular operand.
struct BarrierReceipt {
    selected: Enrollment,
    roots: Vec<RecoveredRoot>,
    pairs: [crate::RootPair; 2],
    frames: Vec<FramePlacement>,
}

impl BarrierReceipt {
    const MAX_FRAMES: usize = 64;
    const MAX_ROOTS: usize = 4;

    fn recheck(&self, reader: &MemberReader) -> Result<(), Error> {
        // Group nearby local placements, but never consume the intervening
        // bytes. A span error also goes through the original exact walker.
        const SPAN: usize = 8 * FRAME_BYTES;
        let mut bytes = [0; SPAN];
        let mut left = self.frames.as_slice();
        while let Some(first) = left.first() {
            let end = left
                .iter()
                .take_while(|p| p.offset - first.offset <= (SPAN - FRAME_BYTES) as u64)
                .count();
            let (span, rest) = left.split_at(end);
            let len = (span[end - 1].offset - first.offset) as usize + FRAME_BYTES;
            reader.file.read_exact_at(&mut bytes[..len], first.offset)?;
            for placement in span {
                let offset = (placement.offset - first.offset) as usize;
                tidefs_canonical_frame::verify(&placement.frame, &bytes[offset..offset + FRAME_BYTES])?;
            }
            left = rest;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum FileQuery<'a> {
    Name(&'a [u8]),
    Range {
        inode: NonZeroU64,
        offset: u64,
        size: u32,
    },
}

pub(super) struct FileRead<'a> {
    query: FileQuery<'a>,
    reply: &'a mut Option<(NamedFile, Vec<u8>)>,
}

pub(super) enum VoterCheck<'a> {
    Observe(Option<FileRead<'a>>),
    Barrier(&'a mut Option<Vec<FramePlacement>>),
    Plan {
        inode: NonZeroU64,
        edit: FileEdit<'a>,
        reply: &'a mut Option<([u8; 32], Vec<u8>)>,
    },
}

impl Enrollment {
    pub(super) fn verify_voter(
        &self,
        view: &PoolView<'_>,
        retained: Retained,
        check: VoterCheck<'_>,
    ) -> Result<(), Error> {
        if view.filesystem_binding.as_ref() != Some(self) {
            return Err(Error::FilesystemBindingMismatch);
        }
        let id = self.binding.dataset;
        let expected = self.cursor.root();
        match check {
            VoterCheck::Barrier(receipt) => {
                // The exact same check as an observation with no operand.
                // Save the complete mark before the verifier consumes it,
                // but publish the receipt only after verification succeeds.
                let frames = (retained.places.len() <= BarrierReceipt::MAX_FRAMES
                    && retained.external == 0)
                    .then(|| retained.places.values().copied().collect());
                view.verify_voter_data(id, expected, None, retained)?;
                *receipt = frames;
            }
            VoterCheck::Observe(file) => {
                let query = file.as_ref().map(|f| f.query);
                let reply = view.verify_voter_data(id, expected, query, retained)?;
                if let Some(file) = file {
                    *file.reply = reply;
                }
            }
            VoterCheck::Plan { inode, edit, reply } => {
                *reply = Some(view.plan_file_edit(id, expected, inode, edit, retained)?);
            }
        }
        Ok(())
    }
}

enum FilesystemOwner {
    // Selected graph size from this same verified walk. Takeover keeps
    // its leaves and can add one allocator to the two retained views.
    Pending(Box<PendingTakeover>, u64),
    Active(Box<LocalPool>),
}

fn unmarked_prefix(
    member: &MemberReader,
    roots: &crate::root::RetainedRoots,
    frontier: u64,
) -> Result<u64, Error> {
    let mut retained = Retained::default();
    let (view, _) = member.walk_marked(roots, CatalogUse::VerifyFilesystemBinding, &mut retained)?;
    if view.first_free != frontier {
        return Err(Error::InvalidAllocation);
    }
    let used = retained.places.range(..frontier).count() as u64;
    let prefix = frontier
        .checked_sub(LABEL_AREA_BYTES)
        .ok_or(Error::InvalidAllocation)?
        / BLOCK;
    prefix.checked_sub(used).ok_or(Error::InvalidAllocation)
}

impl PendingTakeover {
    fn repair_filesystem_replay(&mut self, selected: Enrollment) -> Result<(), Error> {
        let member = &self.member;
        let window = self.filesystem_window.as_ref().ok_or(Error::InvalidAllocation)?;
        if self.intent.is_some() {
            return Err(Error::FilesystemBindingMismatch);
        }
        // A committed tip can have an older primary on its parity. Complete
        // that backup-first rotation without allocating or creating a root.
        // Keep this exclusive custody pending; only a later edit may take it.
        member.prepare_takeover(&self.scanned)?;
        let expectation = RootExpectation {
            minimum_generation: self.root.stamp.generation.get(),
            expected_digest: Some(self.root.stamp.digest),
        };
        let check = || {
            let (scan, view, _) = member.inspect_catalog(expectation, CatalogUse::VerifyFilesystemBinding)?;
            selected.check(&view)?;
            if view.root != self.root || view.first_free != self.first_free {
                return Err(Error::FilesystemBindingMismatch);
            }
            Ok::<_, Error>(scan)
        };
        let completed = check()?;
        let expected = &self.scanned.roots[self.scanned.roots.len().saturating_sub(2)..];
        if completed.roots != expected {
            return Err(Error::ReadbackMismatch);
        }
        // A predecessor may still have only its primary. Repair that pair
        // from the freshly checked image and then confirm all retained roots.
        let after = if completed.missing_copies() == Some(0) {
            completed
        } else {
            member.repair_missing(&completed)?;
            let after = check()?;
            after.check_repair(&completed)?;
            after
        };
        if Window::read(member, selected.binding, self.first_free)?.cold_start() != window.cold_start()
        {
            return Err(Error::InvalidAllocation);
        }
        self.scanned = after;
        Ok(())
    }
}

impl FilesystemVoterMember {
    pub fn open(
        path: &Path,
        member: MemberIdentity,
        expected: FilesystemBinding,
        prefix: impl FnOnce(u64) -> Result<FilesystemApplyCursor, Error>,
    ) -> Result<Self, Error> {
        let reader = MemberReader::open_filesystem_custody(path, member, true)?;
        let (pending, (selected, live)) = PendingTakeover::inspect_using(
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
                let Some(Dataset::Filesystem(fs)) = view.catalog.get(&expected.dataset.0) else {
                    return Err(Error::FilesystemBindingMismatch);
                };
                Ok((selected, fs.voter_live_frames()))
            },
        )?;
        let mut pending = pending;
        pending.filesystem_window = Some(Window::read(
            &pending.member, selected.binding, pending.first_free,
        )?);
        Ok(Self {
            owner: Some(FilesystemOwner::Pending(Box::new(pending), live)),
            selected,
            barrier: std::sync::Mutex::default(),
        })
    }

    pub fn cursor(&self) -> FilesystemApplyCursor {
        self.selected.cursor
    }

    /// Only for a pristine journal. A reclaimable voter needs no lifetime
    /// limit only if it can keep both views while staging a full batch.
    pub fn enrollment_limit(&self) -> Result<([u8; 32], Option<u64>), Error> {
        let Some(FilesystemOwner::Pending(pending, live)) = self.owner.as_ref() else {
            return Err(Error::FilesystemBindingMismatch);
        };
        let window = pending
            .filesystem_window
            .as_ref()
            .ok_or(Error::InvalidAllocation)?;
        if self.cursor().count() != 0 || window.cold_start() != pending.first_free {
            return Err(Error::FilesystemBindingMismatch);
        }
        let limit = match pending.member.format() {
            crate::MemberFormat::AppendOnly => {
                let bytes = pending
                    .member
                    .layout
                    .backup()
                    .checked_sub(pending.first_free)
                    .ok_or(Error::InvalidAllocation)?;
                Some(crate::filesystem_window::two_cut_offer(bytes / BLOCK))
            }
            crate::MemberFormat::Reclaimable => {
                let prefix = (pending.first_free - LABEL_AREA_BYTES) / BLOCK;
                let arena = (pending.member.layout.backup() - LABEL_AREA_BYTES) / BLOCK;
                let batch = Self::FILE_EDIT_FRAMES.max(Self::rename_frames(true));
                // No edit creates an inode. At most one batch separates
                // retained views. Leave a prefix hole for cold takeover,
                // even if the seal has already reached the end of the arena.
                if prefix < live + batch + 1 {
                    Some(0)
                } else {
                    let spare = arena - live;
                    (spare < 2 * batch).then_some(spare)
                }
            }
            _ => return Err(Error::UnsupportedBacking),
        };
        Ok((self.selected.binding.journal, limit))
    }

    /// Call once before listening, with the cursor projected through the
    /// entire durable committed journal. A prefix ending at the member's
    /// selected edit alone cannot establish that the window is unspent.
    pub fn finish_replay(&mut self, expected: FilesystemApplyCursor) -> Result<(), Error> {
        if self.cursor() != expected {
            return Err(Error::FilesystemBindingMismatch);
        }
        if let FilesystemOwner::Pending(pending, _) = self
            .owner
            .as_mut()
            .ok_or(Error::FilesystemBindingMismatch)?
        {
            if pending.scanned.missing_copies() != Some(0) {
                pending.repair_filesystem_replay(self.selected)?;
            } else if pending.member.format() == crate::MemberFormat::AppendOnly
                && expected.count() != 0
            {
                // The voter persists commit before apply. A cut with any
                // outstanding frame submissions would have left an edit to
                // replay. Applying it would already have taken this owner
                // at the conservative limit, not left it Pending.
                pending
                    .filesystem_window
                    .as_mut()
                    .ok_or(Error::InvalidAllocation)?
                    .resume_completed(pending.first_free);
            }
        }
        Ok(())
    }

    fn take_owner(&mut self, edit_frames: u64) -> Result<Box<LocalPool>, Error> {
        match self.owner.take().ok_or(Error::FilesystemBindingMismatch)? {
            FilesystemOwner::Pending(mut pending, _) => {
                // The cold member has already been matched to this exact
                // committed prefix. A reclaiming takeover needs both mirrors
                // before it can choose its allocator slot within the prefix.
                let append_frames = if pending.member.format() == crate::MemberFormat::Reclaimable {
                    if pending.scanned.missing_copies() != Some(0) {
                        pending.repair_filesystem_replay(self.selected)?;
                    }
                    // The edit can use marked holes after takeover.
                    0
                } else {
                    // Do not publish a takeover that leaves the first
                    // committed edit short of append space on this voter.
                    pending
                        .filesystem_window
                        .as_mut()
                        .ok_or(Error::InvalidAllocation)?
                        .plan_takeover(pending.first_free, edit_frames)?;
                    edit_frames
                };
                let (owner, ()) = pending.finish(
                    append_frames,
                    || Ok(()),
                    JoinedMember::new,
                    JoinedMember::publish_root,
                )?;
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
        charged_frames: u64,
    ) -> Result<RootStamp, Error> {
        let next = self.selected.advance(stamp)?;
        let (after, frames) = self
            .plan_committed_rename(from, to, mode)?
            .ok_or(Error::FilesystemBindingMismatch)?;
        if after != stamp.after || frames != charged_frames {
            return Err(Error::FilesystemBindingMismatch);
        }
        self.publish_committed_edit(next, frames, |owner, selected| {
            owner.publish_committed_rename(selected, stamp, from, to, mode)
        })
    }

    fn publish_committed_edit(
        &mut self,
        next: Enrollment,
        frames: u64,
        publish: impl FnOnce(&mut LocalPool, Enrollment) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let mut owner = self.take_owner(frames)?;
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

    /// Reconstruct the charge even when replay starts past the old namespace.
    pub fn rename_frames(prunes_inode: bool) -> u64 {
        super::namespace::bound_rename_frames(prunes_inode) as u64
    }

    pub const FILE_EDIT_FRAMES: u64 = LocalPool::BOUND_BYTE_EDIT_FRAMES as u64;

    fn verified_edit(
        &self,
        inode: NonZeroU64,
        edit: FileEdit<'_>,
    ) -> Result<([u8; 32], Vec<u8>), Error> {
        let mut reply = None;
        self.selected.walk(
            self.reader()?,
            VoterCheck::Plan {
                inode,
                edit,
                reply: &mut reply,
            },
        )?;
        reply.ok_or(Error::FilesystemBindingMismatch)
    }

    pub fn plan_committed_file_edit(
        &self,
        inode: NonZeroU64,
        edit: FileEdit<'_>,
    ) -> Result<([u8; 32], u64), Error> {
        let (root, _) = self.verified_edit(inode, edit)?;
        Ok((root, Self::FILE_EDIT_FRAMES))
    }

    pub fn apply_committed_file_edit(
        &mut self,
        stamp: FilesystemRenameStamp,
        inode: std::num::NonZeroU64,
        edit: FileEdit<'_>,
    ) -> Result<RootStamp, Error> {
        let next = self.selected.advance(stamp)?;
        let (after, contents) = self.verified_edit(inode, edit)?;
        if after != stamp.after {
            return Err(Error::FilesystemBindingMismatch);
        }
        self.publish_committed_edit(
            next,
            LocalPool::BOUND_BYTE_EDIT_FRAMES as u64,
            |owner, selected| owner.publish_file_edit(selected, stamp, inode, &contents),
        )
    }

    fn reader(&self) -> Result<&MemberReader, Error> {
        let reader = match self
            .owner
            .as_ref()
            .ok_or(Error::FilesystemBindingMismatch)?
        {
            FilesystemOwner::Pending(pending, _) => &pending.member,
            FilesystemOwner::Active(owner) => {
                owner.member.require_writer()?;
                owner.member.reader()
            }
        };
        Ok(reader)
    }

    /// Compute the logical successor and number of appended dependency
    /// frames without staging or publishing any frame.
    pub fn plan_committed_rename(
        &self,
        from: &[u8],
        to: &[u8],
        mode: RenameMode,
    ) -> Result<Option<([u8; 32], u64)>, Error> {
        self.selected.checked_view(self.reader()?)?.rename_root(
            self.selected.binding.dataset,
            from,
            to,
            mode,
        )
    }

    /// Reclaimable voters price peak live space, not the sum of all edits.
    /// A positive append charge must also cover takeover before the first edit.
    pub fn needs_exact_replay(&self, positions: u64) -> Result<bool, Error> {
        if positions == 0 || self.reader()?.format() != crate::MemberFormat::AppendOnly {
            return Ok(false);
        }
        let largest = Self::FILE_EDIT_FRAMES.max(Self::rename_frames(true));
        match self.check_edit_space(positions.saturating_mul(largest)) {
            Ok(()) => Ok(false),
            Err(Error::NoSpace) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// Admission quote under the exclusive member custody held by the voter.
    /// A pending member also needs the allocator frame for abandoned credit.
    pub fn check_edit_space(&self, frames: u64) -> Result<(), Error> {
        match self.owner.as_ref().ok_or(Error::FilesystemBindingMismatch)? {
            FilesystemOwner::Active(owner) => match owner.reserve(frames) {
                Err(Error::NoSpace) if owner.format() == crate::MemberFormat::Reclaimable => {
                    let reader = owner.member.reader();
                    let roots = reader.retained_roots(0)?;
                    // The batch takes unmarked slots first and appends the rest.
                    let holes = unmarked_prefix(reader, &roots, owner.member.next)?;
                    owner.reserve(frames.saturating_sub(holes))
                }
                result => result,
            },
            FilesystemOwner::Pending(pending, live) => {
                let window = pending.filesystem_window.as_ref().ok_or(Error::InvalidAllocation)?;
                let space = takeover_budget(
                    pending.first_free,
                    window.cold_start(),
                    pending.member.layout.backup(),
                )
                .ok_or(Error::InvalidAllocation)?;
                if append_fits(space.post_takeover_append_bytes, frames) {
                    return Ok(());
                }
                if pending.member.format() == crate::MemberFormat::Reclaimable {
                    // Only the allocator must fit before the new frontier
                    // makes abandoned space available to the first edit.
                    if space.post_takeover_append_bytes.is_none()
                        && unmarked_prefix(&pending.member, &pending.scanned, pending.first_free)?
                            == 0
                    {
                        return Err(Error::NoSpace);
                    }
                    let arena = (pending.member.layout.backup() - LABEL_AREA_BYTES) / BLOCK;
                    let extra = u64::from(window.cold_start() > pending.first_free);
                    if frames <= arena.saturating_sub(live + extra) {
                        return Ok(());
                    }
                }
                Err(Error::NoSpace)
            }
        }
    }

    pub fn verify_selected(&self) -> Result<(), Error> {
        let reader = self.reader()?;
        let scanned = reader.retained_roots(0)?;
        let Ok(mut receipt) = self.barrier.lock() else {
            return reader
                .walk_for(
                    &scanned,
                    WalkGoal::Voter(&self.selected, VoterCheck::Observe(None)),
                )
                .map(|_| ());
        };
        if receipt.as_ref().is_some_and(|prior| {
            prior.selected == self.selected
                && prior.roots == scanned.roots
                && prior.pairs == scanned.pairs
                && prior.recheck(reader).is_ok()
        }) {
            return Ok(());
        }
        *receipt = None;
        let mut frames = None;
        reader.walk_for(
            &scanned,
            WalkGoal::Voter(&self.selected, VoterCheck::Barrier(&mut frames)),
        )?;
        if scanned.roots.len() <= BarrierReceipt::MAX_ROOTS {
            *receipt = frames.map(|frames| BarrierReceipt {
                selected: self.selected,
                roots: scanned.roots,
                pairs: scanned.pairs,
                frames,
            });
        }
        Ok(())
    }

    pub fn entries(&self) -> Result<DirectoryEntries, Error> {
        self.selected
            .checked_view(self.reader()?)?
            .into_voter_entries(self.selected.binding.dataset)
    }

    /// Return both name bindings from the same verified selection.
    pub fn rename_operands(&self, from: &[u8], to: &[u8]) -> Result<[Option<NonZeroU64>; 2], Error> {
        self.selected
            .checked_view(self.reader()?)?
            .voter_name_pair(self.selected.binding.dataset, from, to)
    }

    pub fn lookup(&self, name: &[u8]) -> Result<Option<NamedFile>, Error> {
        Ok(self
            .observe_file(FileQuery::Name(name))?
            .map(|(file, _)| file))
    }

    pub fn read_inode(
        &self,
        inode: NonZeroU64,
        offset: u64,
        size: u32,
    ) -> Result<Option<(NamedFile, Vec<u8>)>, Error> {
        self.observe_file(FileQuery::Range {
            inode,
            offset,
            size,
        })
    }

    fn observe_file(&self, query: FileQuery<'_>) -> Result<Option<(NamedFile, Vec<u8>)>, Error> {
        let mut reply = None;
        self.selected.walk(
            self.reader()?,
            VoterCheck::Observe(Some(FileRead {
                query,
                reply: &mut reply,
            })),
        )?;
        Ok(reply)
    }

    pub fn read(&self, name: &[u8]) -> Result<Vec<u8>, Error> {
        self.selected
            .checked_view(self.reader()?)?
            .read_named_file(self.selected.binding.dataset, name)
    }
}

#[cfg(test)]
#[test]
fn publication_readback_rejects_damage_to_the_predecessor() {
    use std::fs;
    use tidefs_canonical_frame::FrameError;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("voter");
    let member = MemberIdentity {
        pool: [1; 16],
        member: [2; 16],
    };
    let id = DatasetId([4; 16]);
    let mut pool = LocalPool::create_new(&path, member, 2 * LABEL_AREA_BYTES + 96 * BLOCK).unwrap();
    pool.create_filesystem(id).unwrap();
    let old = b"before publication";
    pool.create_file(id, b"file", old).unwrap();
    drop(pool);
    let seed = MemberReader::open(&path, member)
        .unwrap()
        .recover_pool(0)
        .unwrap()
        .verified_filesystem_seed(id)
        .unwrap();
    let journal = [3; 32];
    let binding = FilesystemBinding {
        dataset: id,
        slot: 1,
        seed,
        journal,
    };
    LocalPool::bind_filesystem(&path, member, id, 1, seed, || Ok(((), journal))).unwrap();
    let open = |cursor| FilesystemVoterMember::open(&path, member, binding, |_| Ok(cursor));
    let mut voter = open(FilesystemApplyCursor::from_seed(seed)).unwrap();
    let inode = voter.lookup(b"file").unwrap().unwrap().inode;
    let edit = FileEdit::Resize { size: 2 };
    let (after, frames) = voter.plan_committed_file_edit(inode, edit).unwrap();
    let stamp = FilesystemRenameStamp {
        index: 1,
        term: 1,
        entry: [8; 32],
        before: seed,
        after,
    };
    let next = voter.selected.advance(stamp).unwrap();
    let bytes = fs::read(&path).unwrap();
    let mut places = bytes.windows(old.len());
    let at = places.position(|b| b == old).unwrap() as u64;
    assert!(!places.any(|b| b == old));
    let disk = fs::OpenOptions::new().write(true).open(&path).unwrap();
    let result = voter.publish_committed_edit(next, frames, |owner, current| {
        let published = owner.publish_file_edit(current, stamp, inode, &old[..2])?;
        assert!(matches!(
            current.checked_view(owner.member.reader()),
            Err(Error::FilesystemBindingMismatch)
        ));
        // Both copies are stable. Only the old root still needs this frame.
        disk.write_all_at(b"!", at).unwrap();
        disk.sync_all().unwrap();
        Ok(published)
    });
    assert!(matches!(
        result,
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert!(voter.owner.is_none());
    assert_eq!(voter.cursor(), FilesystemApplyCursor::from_seed(seed));
    drop(voter);
    disk.write_all_at(&old[..1], at).unwrap();
    disk.sync_all().unwrap();
    let recovered = open(next.cursor).unwrap();
    assert_eq!(recovered.read(b"file").unwrap(), &old[..2]);
}
