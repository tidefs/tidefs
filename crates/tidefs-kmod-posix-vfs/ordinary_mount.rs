// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select and authenticate an ordinary named filesystem and examine its namespace.
mod content;
mod create;
mod directory;
mod directory_edit;
mod envelope;
mod fold;
mod growth;
mod growth_map;
mod namespace;
mod rename;
mod retirement;
mod times;
mod unlink;
mod write;

use crate::{
    blake3,
    ordinary::{
        self,
        append::RawAppend,
        catalog::TargetKind,
        pool_root_wire::{self, Dataset},
        publish::WriteBase,
        receipt::{admit_filesystem_open, admit_filesystem_writer, admit_pool_root, VerifiedPoolRoot},
        Member,
    },
    root_authentication_wire as wire,
};
use core::{cell::UnsafeCell, ffi::c_void, slice, str};
use kernel::{
    alloc::KBox,
    error::code,
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
    sync::Arc,
};

unsafe extern "C" {
    fn tidefs_ordinary_clear_mount_key(key: *mut u8);
    fn tidefs_ordinary_mac_matches(expected: *const u8, recorded: *const u8) -> bool;
}

fn key_rejected() -> Error {
    Error::from_errno(-(kernel::bindings::EKEYREJECTED as i32))
}

fn split_target(target: &str) -> Result<(&str, &str)> {
    let (pool, name) = target.split_once('/').ok_or(code::EINVAL)?;
    if pool.is_empty() || pool.len() > 63 || name.contains('@') {
        return Err(code::EINVAL);
    }
    ordinary::catalog_wire::validate_path(name).map_err(|_| code::EINVAL)?;
    Ok((pool, name))
}

fn authenticated_commit(bytes: &[u8], generation: u64, key: &[u8; 32]) -> Result<wire::Commit> {
    let root = wire::Commit::decode(bytes).map_err(|error| match error {
        wire::FrameError::Invalid(_) => ordinary::dirty(),
        wire::FrameError::FutureVersion(_) => ordinary::unsupported(),
    })?;
    let auth = root.authentication.as_ref().ok_or_else(key_rejected)?;
    if auth.record_version != wire::ROOT_AUTHENTICATION_RECORD_VERSION
        || auth.algorithm_suite != wire::ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID
        || auth.policy_epoch != wire::ROOT_AUTHENTICATION_POLICY_EPOCH
    {
        return Err(ordinary::unsupported());
    }
    let mut transcript = [0; wire::TRANSCRIPT_BYTES];
    let mut at = 0;
    root.transcript(auth).feed(|bytes| {
        transcript[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    });
    let actual = blake3::keyed_hash_one_chunk(key, &transcript[..at]).ok_or(code::EIO)?;
    // SAFETY: both digest pointers refer to 32 initialized bytes for this call.
    if !unsafe { tidefs_ordinary_mac_matches(actual.as_bytes().as_ptr(), auth.code.as_ptr()) } {
        return Err(key_rejected());
    }
    if root.generation != generation
        || root.transaction == 0
        || (root.manifest_entries == 0 && root.manifest_checksum == 0)
    {
        return Err(ordinary::dirty());
    }
    Ok(root)
}

fn prepared_commit(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
) -> Result<wire::Commit> {
    let prepared = held.prepared.as_ref().ok_or_else(ordinary::dirty)?;
    let root = pool_root_wire::Root::decode(&prepared.bytes).map_err(|_| ordinary::dirty())?;
    let next = root.datasets().nth(row).ok_or_else(ordinary::dirty)?;
    if next.id != reference.id
        || next.kind != reference.kind
        || next.generation
            != reference
                .generation
                .checked_add(1)
                .ok_or_else(ordinary::dirty)?
    {
        return Err(ordinary::dirty());
    }
    let bytes = held
        .objects()
        .locate(next.key, next.digest, true)?
        .read(held.member, wire::AUTHENTICATED_COMMIT_BYTES)?;
    let commit = wire::Commit::decode(bytes.as_slice()).map_err(|_| ordinary::dirty())?;
    if commit.generation != next.generation {
        return Err(ordinary::dirty());
    }
    Ok(commit)
}

// A rollover changes placement of the raw append cursor, not the next Pool
// or dataset generation. Do not retry until both span selectors are durable.
fn publish_graph(
    member: &Member,
    base: &mut ordinary::publish::WriteBase,
    graph: &[ordinary::publish::NewObject],
    started: &mut bool,
    projection_key: Option<&[u8; 32]>,
) -> Result<()> {
    use ordinary::publish::publish;
    let mut unfunded = None;
    let first = publish(member, base, graph, started, &mut unfunded, |_| Ok(()));
    let Some(credit) = unfunded else { return first; };
    debug_assert!(!*started);
    ordinary::rollover::rotate_quoted(
        member,
        base,
        started,
        credit,
        |member, base, rows| match projection_key {
            Some(key) => retirement::project(member, base, rows, key),
            None => Ok(None),
        },
    )?;
    publish(member, base, graph, started, &mut None, |_| Ok(()))
}

// The publisher installed the exact read-back index after selecting both
// normal receipts. Read the full signed filesystem from that index, not
// from proposed bodies, and never install this view if admission fails.
#[inline(never)]
fn verify_published(
    member: &Member,
    base: &mut WriteBase,
    key: &[u8; 32],
    head: u64,
    started: &mut bool,
    resident: Option<&namespace::Namespace>,
) -> Result<(namespace::Namespace, write::Writer)> {
    let next = base.reference;
    let objects = base.objects(member);
    let bytes = objects
        .locate(next.key, next.digest, true)?
        .read(member, wire::AUTHENTICATED_COMMIT_BYTES)?;
    let root = authenticated_commit(&bytes, next.generation, key)?;
    let auth = root.authentication.as_ref().ok_or_else(key_rejected)?;
    let namespace = envelope::verify(&objects, next.id, &root, auth, resident, false)?.namespace;
    let next_head = write::read_head(&objects, next.id)?;
    if next_head != head {
        return Err(ordinary::dirty());
    }
    let ranges = write::Ranges::read_selected(&objects, next.id, &root, &namespace, next_head)?;
    if !ranges.is_empty() {
        return Err(ordinary::dirty());
    }
    let cleanup = if next_head == 0 { write::raw_cleanup_count(&objects, next.id) } else { next_head };
    if base.choice.intent.is_some_and(|held| held.dataset == next.id) {
        ordinary::publish::clear_folded_intent(
            member, base.id, &mut base.choice, next.id, auth.intent_coverage, started,
        )?;
    }
    let writer = write::Writer::new(
        RawAppend::from_publication(base),
        next.id,
        &root,
        namespace.max_data_version(),
        0,
        cleanup,
        ranges,
    )?;
    Ok((namespace, writer))
}

enum Mutation<'a> {
    Create(&'a create::Create<'a>),
    Grow(&'a growth::Extend<'a>),
    Resize(&'a growth::Resize),
    Rename(&'a rename::Rename<'a>),
    Unlink(&'a unlink::Unlink<'a>),
    Times(&'a times::Times),
}

struct MutationPlan {
    base: WriteBase,
    graph: KVVec<ordinary::publish::NewObject>,
    head: u64,
}

// Only the cached path needs to move a WriteBase by value. Keep that move
// off the call stack for cold receipt admission.
#[inline(never)]
fn recycle_mutation_base<'a>(
    member: &'a Member,
    pool: &str,
    frontier: &mut Option<WriteBase>,
    started: &mut bool,
) -> Result<KBox<VerifiedPoolRoot<'a>>> {
    let base = frontier.take().ok_or_else(ordinary::dirty)?;
    base.recycle(member, pool).inspect_err(|_| *started = true)
}

// This frame returns before the mutation publishes or verifies its successor.
// The caller still holds the same member, exclusive owner and I/O lock.
#[inline(never)]
fn plan_mutation(
    member: &Member,
    name: &str,
    held: KBox<VerifiedPoolRoot<'_>>,
    key: &[u8; 32],
    request: Mutation<'_>,
    resident: &namespace::Namespace,
) -> Result<KBox<MutationPlan>> {
    if held.prepared.is_some() {
        return Err(ordinary::unsupported());
    }
    let (row, reference) = ordinary::catalog::resolve(
        held.bytes.as_slice(),
        name,
        held.id.device_guid,
        held.next,
        TargetKind::Filesystem,
        true,
    )?;
    let object = held
        .objects()
        .locate(reference.key, reference.digest, false)?;
    let bytes = object.read(member, wire::AUTHENTICATED_COMMIT_BYTES)?;
    let root = authenticated_commit(&bytes, reference.generation, key)?;
    let auth = root.authentication.as_ref().ok_or_else(key_rejected)?;
    let objects = held.objects();
    let head = write::read_head(&objects, reference.id)?;
    let state = envelope::verify(&objects, reference.id, &root, auth, Some(resident), false)?;
    let ranges =
        write::Ranges::read_selected(&objects, reference.id, &root, &state.namespace, head)?;
    let pending = if !ranges.is_empty() {
        let Mutation::Rename(r) = &request else { return Err(ordinary::unsupported()) };
        if !matches!(r.edit, rename::NameEdit::Remove(_)) {
            return Err(ordinary::unsupported());
        }
        let file = ranges.checkpoint_file(&state.namespace, head, write::Checkpoint::Fsync(r.child))?
            .ok_or_else(ordinary::unsupported)?;
        let birth = held.first_placement_generation()?;
        Some((file, birth))
    } else {
        None
    };
    let (graph, placement) = match request {
        Mutation::Create(r) => {
            let placement = if r.kind == create::Kind::Symlink {
                Some(held.first_placement_generation()?)
            } else {
                None
            };
            (create::plan(&held, reference, &root, &state, r, key, None)?, placement)
        },
        Mutation::Grow(r) => {
            let (graph, birth) = growth::plan(&held, reference, &root, &state, r, key, None)?;
            (graph, Some(birth))
        }
        Mutation::Resize(r) => {
            let (graph, birth) = growth::resize(&held, reference, &root, &state, r, key, None)?;
            (graph, Some(birth))
        },
        Mutation::Rename(r) => (
            rename::plan(&held, reference, &root, &state, r, key, None,
                pending.as_ref().map(|(file, birth)| (file, *birth)))?,
            pending.as_ref().map(|(_, birth)| *birth),
        ),
        Mutation::Unlink(r) => (
            unlink::plan(&held, reference, &root, &state, r, key, None)?,
            None,
        ),
        Mutation::Times(r) => (times::plan(&held, reference, &root, &state, r, key, None)?, None),
    };
    let base = ordinary::publish::WriteBase::from_held(held, row, reference)?;
    if let Some(birth) = placement {
        if base.first_placement_generation()? != birth {
            return Err(ordinary::dirty());
        }
    }
    Ok(KBox::new(MutationPlan { base, graph, head }, GFP_KERNEL)?)
}

#[inline(never)]
fn mutate(
    member: &Member,
    target: &str,
    key: &[u8; 32],
    request: Mutation<'_>,
    started: &mut bool,
    frontier: &mut Option<WriteBase>,
    resident: &namespace::Namespace,
) -> Result<(namespace::Namespace, write::Writer)> {
    let (pool, name) = split_target(target).inspect_err(|_| *frontier = None)?;
    // Admission returns before entering the graph planning frame. Both
    // phases still check the same authority under the same exclusive owner.
    let held = if frontier.is_some() {
        recycle_mutation_base(member, pool, frontier, started)?
    } else {
        admit_filesystem_writer(member, pool)?
    };
    let mut plan = plan_mutation(member, name, held, key, request, resident)?;
    let MutationPlan { base, graph, head } = &mut *plan;
    let head = *head;
    let previous_span = base.span;
    publish_graph(
        member,
        base,
        graph,
        started,
        (head == 0).then_some(key),
    )?;
    let (namespace, writer) = verify_published(member, base, key, head, started, Some(resident))?;
    // Rebuild once after rotation; the inventory and append window have
    // changed. A subsequent confirmed non-rotating write can retain again.
    if base.span == previous_span {
        *frontier = Some(KBox::into_inner(plan).base);
    }
    Ok((namespace, writer))
}

struct SelectedMount<'a> {
    held: KBox<VerifiedPoolRoot<'a>>,
    row: usize,
    reference: Dataset,
    root: wire::Commit,
    state: envelope::Verified,
    ranges: write::Ranges,
    head: u64,
}

#[inline(never)]
fn check_mount_intent_repair(
    repair: &ordinary::raw_receipt_wire::IntentRepair,
    dataset: [u8; 16],
    auth: &wire::Authentication,
) -> Result<()> {
    let bound = repair.next.intent.as_ref()
        .or(repair.old.intent.as_ref())
        .ok_or_else(ordinary::dirty)?;
    if bound.dataset != dataset
        || if repair.next.intent.is_none() {
            auth.intent_coverage != bound.coverage_digest()
        } else {
            auth.code != bound.base_root
        }
    {
        return Err(ordinary::dirty());
    }
    Ok(())
}

// Keep the verified inventory and namespace off the caller's stack while
// replanning a prepared update. Allocate before serial promotion can write.
#[inline(never)]
fn select_mount<'a>(
    member: &'a Member,
    target: &str,
    key: &[u8; 32],
    writable: bool,
    owned: bool,
    stream_clean_reads: bool,
    allow_split: bool,
    mut started: Option<&mut bool>,
) -> Result<KBox<SelectedMount<'a>>> {
    let (pool, name) = split_target(target)?;
    let mut held = if writable && allow_split {
        admit_filesystem_open(member, pool)?
    } else if writable {
        admit_filesystem_writer(member, pool)?
    } else {
        admit_pool_root(member, pool, false)?
    };
    let (row, reference) = ordinary::catalog::resolve(
        held.bytes.as_slice(),
        name,
        held.id.device_guid,
        held.next,
        TargetKind::Filesystem,
        writable,
    )?;
    if writable && held.intent.is_some_and(|intent| intent.dataset != reference.id) {
        return Err(ordinary::unsupported());
    }
    let object = held
        .objects()
        .locate(reference.key, reference.digest, false)?;
    let bytes = object.read(member, wire::AUTHENTICATED_COMMIT_BYTES)?;
    let root = authenticated_commit(&bytes, reference.generation, key)?;
    let auth = root.authentication.as_ref().ok_or_else(key_rejected)?;
    let objects = held.objects();
    let head = write::read_head(&objects, reference.id)?;
    if head != 0 && !owned {
        return Err(ordinary::unsupported());
    }
    let stream_chunks = stream_clean_reads && !writable && head == 0;
    let state = envelope::verify(&objects, reference.id, &root, auth, None, stream_chunks)?;
    let ranges =
        write::Ranges::read_selected(&objects, reference.id, &root, &state.namespace, head)?;
    let selected = KBox::new_uninit(GFP_KERNEL)?;
    if let Some(repair) = held.intent_repair.as_ref() {
        if !owned {
            return Err(ordinary::dirty());
        }
        match repair {
            ordinary::receipt::FilesystemIntentRepair::Witnessed(repair) => {
                check_mount_intent_repair(repair, reference.id, auth)?;
            }
            ordinary::receipt::FilesystemIntentRepair::MissingWitness => {
                let bound = held.intent.as_ref().ok_or_else(ordinary::dirty)?;
                if bound.dataset != reference.id || bound.base_root != auth.code {
                    return Err(ordinary::dirty());
                }
            }
        }
        held.repair_intent_choice(started.as_deref_mut().ok_or_else(ordinary::unsupported)?)?;
    }
    if writable && held.empty_window_header.is_some() {
        if !owned { return Err(ordinary::unsupported()); }
        held.initialize_empty_window(started.as_deref_mut().ok_or_else(ordinary::unsupported)?)?;
    }
    // Authenticate the named view before switching either raw span selector.
    // Re-admission verifies the new inventory without changing the catalog,
    // range head, or selected dataset that produced `state` and `ranges`.
    if held
        .write
        .as_ref()
        .is_some_and(|cursor| cursor.requires_inventory())
    {
        if !owned || !ranges.is_empty() {
            return Err(ordinary::unsupported());
        }
        let started = started.ok_or_else(ordinary::unsupported)?;
        held = ordinary::rollover::promote_serial(held, pool, row, reference, started)?;
    }
    Ok(selected.write(SelectedMount {
        held,
        row,
        reference,
        root,
        state,
        ranges,
        head,
    }))
}

#[inline(never)]
fn recover_selected(selected: &SelectedMount<'_>, key: &[u8; 32], started: &mut bool) -> Result {
    let SelectedMount {
        held,
        row,
        reference,
        root,
        state,
        ranges,
        head,
    } = selected;
    let (row, reference, head) = (*row, *reference, *head);
    if ranges.is_empty() {
        let next = prepared_commit(held, row, reference)?;
        if next.next_inode == root.next_inode && next.inode_count == root.inode_count {
            // Exchange ends with two inode records before the common commit
            // tail. Identify the namespace suffix before single-inode edits.
            if !rename::recover(held, row, reference, root, &next, state, key, started, None)?
                && !times::recover(held, row, reference, root, &next, state, key, started)?
            {
                growth::recover(held, row, reference, root, &next, state, key, started)?;
            }
        } else if next.next_inode == root.next_inode
            && next.inode_count.checked_add(1) == Some(root.inode_count)
        {
            if !rename::recover(held, row, reference, root, &next, state, key, started, None)? {
                unlink::recover(held, row, reference, root, &next, state, key, started)?;
            }
        } else {
            create::recover(held, row, reference, root, &next, state, key, started)?;
        }
    } else {
        let file = ranges
            .checkpoint_file(&state.namespace, head, write::Checkpoint::Prepared)?
            .ok_or_else(ordinary::unsupported)?;
        let next = prepared_commit(held, row, reference)?;
        if next.next_inode != root.next_inode || next.inode_count != root.inode_count {
            return Err(ordinary::dirty());
        }
        // A pure checkpoint has no new directory at the namespace suffix.
        // Both paths must replan and match the exact graph before sealing.
        if !rename::recover(
            held,
            row,
            reference,
            root,
            &next,
            state,
            key,
            started,
            Some(&file),
        )? {
            fold::recover(held, row, reference, root, state, &file, key, started)?;
        }
    }
    Ok(())
}

#[inline(never)]
fn publish_selected(
    member: &Member,
    selected: KBox<SelectedMount<'_>>,
    graph: &[ordinary::publish::NewObject],
    birth: u64,
    started: &mut bool,
) -> Result {
    let SelectedMount {
        held,
        row,
        reference,
        ..
    } = KBox::into_inner(selected);
    let mut base = WriteBase::from_held(held, row, reference)?;
    if base.first_placement_generation()? != birth {
        return Err(ordinary::dirty());
    }
    publish_graph(member, &mut base, graph, started, None)
}

#[inline(never)]
fn finish_selected(
    selected: KBox<SelectedMount<'_>>,
    writable: bool,
    result: KBox<core::mem::MaybeUninit<VerifiedMount>>,
) -> Result<KBox<VerifiedMount>> {
    let SelectedMount {
        held,
        reference,
        root,
        state,
        ranges,
        head,
        ..
    } = KBox::into_inner(selected);
    let namespace = state.namespace;
    if writable {
        let cleanup = if ranges.is_empty() {
            if head != 0 { head } else { write::raw_cleanup_count(&held.objects(), reference.id) }
        } else { 0 };
        // Only the checked head selects entries. A complete raw record
        // for its next slot can survive an interrupted append; the writer
        // replaces both raw keys at that slot before advancing the head.
        let writer = write::Writer::new(
            ordinary::append::RawAppend::from_held(&held)?,
            reference.id,
            &root,
            namespace.max_data_version(),
            if ranges.is_empty() { 0 } else { head },
            cleanup,
            ranges,
        )?;
        Ok(result.write((namespace, write::Ranges::default(), Some(writer))))
    } else {
        Ok(result.write((namespace, ranges, None)))
    }
}

#[inline(never)]
fn verify_root_once<'a>(
    member: &'a Member,
    target: &str,
    key: &[u8; 32],
    writable: bool,
    owned: bool,
    mode: Option<write::Checkpoint>,
    mut started: Option<&mut bool>,
) -> Result<Option<KBox<SelectedMount<'a>>>> {
    let mut selected = select_mount(
        member,
        target,
        key,
        writable,
        owned,
        !writable,
        matches!(mode, Some(write::Checkpoint::Eligible)),
        started.as_deref_mut(),
    )?;
    if selected.held.has_split_inventory() {
        if !owned || selected.head != 0 || !selected.ranges.is_empty() {
            return Err(ordinary::dirty());
        }
        selected.held.repair_split_inventory(started.ok_or_else(ordinary::unsupported)?)?;
        return Ok(None); // Re-admit through the strict settled path.
    }
    if selected.held.prepared.is_some() {
        let started = started.ok_or_else(ordinary::unsupported)?;
        recover_selected(&selected, key, started)?;
        return Ok(None);
    }
    if let Some(mode) = mode {
        let started = started.as_deref_mut().ok_or_else(ordinary::unsupported)?;
        if let Some(file) =
            selected
                .ranges
                .checkpoint_file(&selected.state.namespace, selected.head, mode)?
        {
            if let Some((graph, birth)) = fold::plan(
                &selected.held,
                selected.reference,
                &selected.root,
                &selected.state,
                &file,
                key,
            )? {
                publish_selected(member, selected, &graph, birth, started)?;
                return Ok(None);
            }
        }
    }
    if writable && selected.ranges.is_empty() {
        let id = selected.reference.id;
        if selected.held.intent.is_some_and(|held| held.dataset == id) {
            let coverage = selected.root.authentication.as_ref().ok_or_else(key_rejected)?.intent_coverage;
            let member_id = selected.held.id;
            let cursor = selected.held.write.as_mut().ok_or(code::EROFS)?;
            ordinary::publish::clear_folded_intent(
                member, member_id, &mut cursor.choice, id, coverage,
                started.ok_or_else(ordinary::unsupported)?,
            )?;
            selected.held.intent = None;
        }
    }
    Ok(Some(selected))
}

type VerifiedMount = (namespace::Namespace, write::Ranges, Option<write::Writer>);

// Do not reserve a by-value Writer return slot while verifying the member.
// Both attempts carry the selected authority by pointer, and the result
// allocation must succeed before either attempt may repair or publish.
#[inline(never)]
fn verify_root(
    member: &Member,
    target: &str,
    key: &[u8; 32],
    writable: bool,
    owned: bool,
    fold: (write::Checkpoint, &mut bool),
) -> Result<KBox<VerifiedMount>> {
    let result = KBox::new_uninit(GFP_KERNEL)?;
    let (mode, started) = fold;
    let selected = match verify_root_once(
        member,
        target,
        key,
        writable,
        owned,
        writable.then_some(mode),
        writable.then_some(&mut *started),
    )? {
        Some(selected) => selected,
        // Re-admit the published image through the same receipt, object and
        // authentication checks. The old head stays until eligible slot reuse.
        None => verify_root_once(member, target, key, writable, owned, None, writable.then_some(started))?
            .ok_or_else(ordinary::dirty)?,
    };
    finish_selected(selected, writable, result)
}

unsafe extern "C" {
    fn tidefs_ordinary_owner_release(owner: *mut c_void);
    fn tidefs_ordinary_owner_require_recovery(owner: *mut c_void);
}

struct OwnedMount(*mut c_void);

impl Drop for OwnedMount {
    fn drop(&mut self) {
        // SAFETY: this token owns a C registry reservation.
        unsafe { tidefs_ordinary_owner_release(self.0) }
    }
}

struct Mount {
    namespace: namespace::Namespace,
    ranges: write::Ranges,
    // An owned member pointer is pinned by _owned until kill_sb; otherwise
    // _member owns the same admission handle. The C mutex orders access to
    // the writable view. Clean read-only chunks are reread through custody.
    borrowed: *const Member,
    live: UnsafeCell<Option<Live>>,
    _member: Option<Member>,
    _owned: Option<OwnedMount>,
}

/// The C I/O mutex protects this state and every borrow from its live graph.
/// Read-only mounts use only the immutable initial namespace.
enum DetachedData {
    Directory,
    File(Arc<content::File>, bool),
    Private(KVVec<u8>),
    Symlink(KVVec<u8>),
}

struct Detached {
    attr: namespace::Attr,
    data: DetachedData,
    charge: usize,
}

struct Live {
    detached: RBTree<u64, Detached>,
    detached_bytes: usize,
    current: Option<namespace::Namespace>,
    frontier: Option<WriteBase>,
    writer: write::Writer,
    target: KVVec<u8>,
    key: [u8; 32],
}

impl Drop for Live {
    fn drop(&mut self) {
        // SAFETY: this is the unique owned 32-byte mount key.
        unsafe { tidefs_ordinary_clear_mount_key(self.key.as_mut_ptr()) };
    }
}

impl Live {
    fn for_mount(writer: write::Writer, target: &str) -> Result<Self> {
        let mut name = KVVec::new();
        name.extend_from_slice(target.as_bytes(), GFP_KERNEL)?;
        Ok(Self {
            detached: RBTree::new(),
            detached_bytes: 0,
            current: None,
            frontier: None,
            writer,
            target: name,
            key: [0; 32],
        })
    }

    #[inline(never)]
    fn prepare_detach(
        &self,
        namespace: &namespace::Namespace,
        child: u64,
        stamp: i64,
        directory: bool,
        writable: bool,
    ) -> Result<(RBTreeNode<u64, Detached>, usize, namespace::Attr)> {
        let (mut attr, data, charge) = if directory {
            (namespace.remove_empty_dir(child)?, DetachedData::Directory, 256)
        } else if namespace.inode_kind(child)? == namespace::SYMLINK {
            let (attr, _, target) = namespace.unlink_symlink_base(child)?;
            let charge = 256usize.checked_add(target.len()).ok_or(code::EOVERFLOW)?;
            let mut copy = KVVec::new();
            copy.extend_from_slice(target, GFP_KERNEL)?;
            (attr, DetachedData::Symlink(copy), charge)
        } else {
            let (attr, _, file) = namespace.unlink_base(child)?;
            let charge = file.iter().try_fold(256usize, |n, e| {
                n.checked_add(e.charge())
                    .ok_or(code::EOVERFLOW)
            })?;
            if writable {
                attr.permit_detached_write()?;
            }
            (attr, DetachedData::File(file.clone(), writable), charge)
        };
        attr.detach(stamp);
        let total = self
            .detached_bytes
            .checked_add(charge)
            .filter(|&n| n <= content::RESIDENT_BUDGET)
            .ok_or(code::ENOMEM)?;
        if self.detached.get(&child).is_some() {
            return Err(ordinary::dirty());
        }
        // Reserve the bounded pin before publication. Files share their
        // verified extent vector; a symlink owns only a small target copy.
        let pin = RBTreeNode::new(child, Detached { attr, data, charge }, GFP_KERNEL)?;
        Ok((pin, total, attr))
    }

    // Called with the inode's VFS lock and the mount I/O mutex held. The
    // immutable pin remains readable until allocation and copying succeed.
    fn edit_detached(
        &mut self, inode: u64, offset: u64, write: Option<&[u8]>, stamp: u64,
    ) -> Result<namespace::Attr> {
        if self.writer.is_fenced() {
            return Err(code::EIO);
        }
        let pin = self.detached.get_mut(&inode).ok_or_else(ordinary::unsupported)?;
        let size = pin.attr.size();
        let eof = match write {
            Some(bytes) => size.max(offset.checked_add(bytes.len() as u64).ok_or(code::EFBIG)?),
            None => offset,
        };
        let length = usize::try_from(eof).map_err(|_| code::EFBIG)?;
        if length > content::RESIDENT_BUDGET - 256 {
            return Err(code::EFBIG);
        }
        let keep = size.min(eof) as usize;
        match &mut pin.data {
            DetachedData::Private(bytes) if length <= bytes.len() => {
                // Bytes after EOF are not observable, and are cleared if
                // this range becomes visible again on a later extension.
                bytes[keep..length].fill(0);
            },
            DetachedData::Private(_) | DetachedData::File(_, true) => {
                let available = content::RESIDENT_BUDGET - self.detached_bytes;
                if length + 256 > available {
                    return Err(code::ENOMEM);
                }
                let mut next = KVVec::from_elem(0u8, length, GFP_KERNEL)?;
                let charge = next.capacity() + 256;
                if charge > available {
                    return Err(code::ENOMEM);
                }
                match &pin.data {
                    DetachedData::Private(bytes) => next[..keep].copy_from_slice(&bytes[..keep]),
                    DetachedData::File(file, true) => {
                        let mut at = 0;
                        while at < keep {
                            let (data, n) = namespace::file_segment(file, size, at as u64, keep - at)?;
                            if n == 0 {
                                return Err(ordinary::dirty());
                            }
                            if let Some(data) = data {
                                next[at..at + n].copy_from_slice(data);
                            }
                            at += n;
                        }
                    },
                    _ => return Err(ordinary::dirty()),
                }
                self.detached_bytes = self.detached_bytes - pin.charge + charge;
                pin.charge = charge;
                pin.data = DetachedData::Private(next);
            },
            _ => return Err(ordinary::unsupported()),
        }
        if let (Some(data), DetachedData::Private(bytes)) = (write, &mut pin.data) {
            let at = offset as usize;
            bytes[at..at + data.len()].copy_from_slice(data);
        }
        pin.attr.set_detached_size(eof, stamp);
        Ok(pin.attr)
    }

    // Admit the actual native fold shape once per selected root and inode,
    // before the first range can be acknowledged. Later bytes/timestamps
    // change digests, not graph geometry or the generation-scoped names.
    #[inline(never)]
    fn quote_overwrite(&mut self, member: &Member, inode: u64) -> Result<()> {
        if self.writer.quoted_fold(inode).is_some() { return Ok(()); }
        let target = str::from_utf8(&self.target).map_err(|_| ordinary::dirty())?;
        // This is a read-only admission of the root, not a read-only mount.
        // The fold planner needs resident extents to quote the actual graph.
        let selected = select_mount(member, target, &self.key, false, true, false, false, None)?;
        if selected.head != 0 || selected.held.intent.is_some() {
            return Err(ordinary::unsupported());
        }
        let (version, bytes) = selected.state.namespace.single_checkpoint_extent(inode)?
            .ok_or_else(ordinary::unsupported)?;
        let file = write::CheckpointFile {
            inode, version, timestamp: 0,
            bytes: write::CheckpointBytes::Borrowed(bytes),
            // Content-dependent root keys are rebuilt at publication; use a
            // nonzero transcript of the same width for the admission probe.
            intent_coverage: [1; 32],
        };
        let (graph, birth) = fold::plan(&selected.held, selected.reference, &selected.root,
            &selected.state, &file, &self.key)?.ok_or_else(ordinary::unsupported)?;
        birth.checked_add(graph.len() as u64).filter(|n| *n < u64::MAX).ok_or(code::EOVERFLOW)?;
        ordinary::publish::verify_graph_vacancy(&selected.held.index, &graph)?;
        let root = pool_root_wire::Root::decode(&selected.held.bytes).map_err(|_| ordinary::dirty())?;
        let (row, frontier) = root.singleton_dataset_offsets(selected.row, selected.reference.kind)
            .ok_or_else(ordinary::unsupported)?;
        ordinary::publish::successor_root(&selected.held.bytes, row, frontier, selected.reference,
            graph.last().ok_or_else(ordinary::dirty)?.reference, selected.held.next)?;
        let quote = ordinary::publish::Credit::cold_fold(selected.held.bytes.len(), &graph)?;
        self.writer.bind_fold_quote(&selected.root, selected.reference.id, inode, quote)
    }

    #[inline(never)]
    fn replenish_for_overwrite(&mut self, member: &Member, inode: u64, len: usize) -> Result<()> {
        let Some(need) = self.writer.replenish_credit(member, inode, len)? else { return Ok(()); };
        self.frontier = None;
        let mut started = false;
        match self.replenish_empty_span(member, inode, need, &mut started) {
            Ok(writer) => { self.writer = writer; Ok(()) }
            Err(error) => {
                if started { self.writer.fence(); }
                Err(error)
            }
        }
    }

    #[inline(never)]
    fn replenish_empty_span(&self, member: &Member, inode: u64, need: ordinary::publish::Credit,
        started: &mut bool) -> Result<write::Writer> {
        let target = str::from_utf8(&self.target).map_err(|_| ordinary::dirty())?;
        // Existing mounted custody: neither admission may repair the medium.
        let selected = select_mount(member, target, &self.key, true, true, false, false, None)?;
        if selected.held.prepared.is_some() || selected.held.intent.is_some()
            || selected.head != 0 || !selected.ranges.is_empty() {
            return Err(ordinary::dirty());
        }
        self.writer.check_empty_cursor(&RawAppend::from_held(&selected.held)?, &selected.held.objects())?;
        let SelectedMount { held, row, reference, .. } = KBox::into_inner(selected);
        let mut base = WriteBase::from_held(held, row, reference)?;
        let quote = RawAppend::quote_rollover(member, base.member_end, need)?;
        ordinary::rollover::rotate_quoted(member, &mut base, started, quote,
            |member, base, rows| retirement::project(member, base, rows, &self.key))?;
        let selected = select_mount(member, target, &self.key, true, true, false, false, None)?;
        if selected.held.prepared.is_some() || selected.held.intent.is_some()
            || selected.head != 0 || !selected.ranges.is_empty() || selected.reference.encode() != reference.encode()
            || RawAppend::from_held(&selected.held)? != RawAppend::from_publication(&base) {
            return Err(ordinary::dirty());
        }
        let cleanup = write::checked_raw_cleanup_count(&selected.held.objects(), reference.id)?;
        let mut writer = write::Writer::new(RawAppend::from_held(&selected.held)?, reference.id,
            &selected.root, selected.state.namespace.max_data_version(), 0, cleanup, write::Ranges::default())?;
        self.writer.check_replenished(&writer)?;
        writer.bind_fold_quote(&selected.root, reference.id, inode,
            self.writer.quoted_fold(inode).ok_or_else(ordinary::dirty)?)?;
        Ok(writer)
    }

    #[inline(never)]
    fn checkpoint(&mut self, member: &Member, mode: write::Checkpoint) -> Result<()> {
        self.frontier = None;
        let target = str::from_utf8(&self.target).map_err(|_| ordinary::dirty())?;
        let mut started = false;
        let selected = verify_root(member, target, &self.key, true, true, (mode, &mut started));
        if !started {
            return selected.and(Err(match mode {
                write::Checkpoint::Fsync(_) => ordinary::unsupported(),
                _ => code::ENOSPC,
            }));
        }
        self.install_checkpoint(selected)
    }

    #[inline(never)]
    fn install_checkpoint(&mut self, selected: Result<KBox<VerifiedMount>>) -> Result<()> {
        match selected.map(KBox::into_inner) {
            Ok((ns, _, Some(writer))) => {
                self.current = Some(ns);
                self.writer = writer;
                Ok(())
            }
            result => {
                // The old append cursor can no longer be trusted after any
                // publication write. Keep it fenced even if re-admission
                // could not allocate or did not return writable custody.
                self.writer.fence();
                result.and(Err(ordinary::dirty()))
            }
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        if let Some(owner) = &self._owned {
            if self
                .live
                .get_mut()
                .as_ref()
                .is_some_and(|live| live.writer.is_fenced())
            {
                // SAFETY: this mount still owns the reservation. Record the
                // fence before its destructor releases the final borrow.
                unsafe { tidefs_ordinary_owner_require_recovery(owner.0) };
            }
        }
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_claim_pool(
    input: *mut c_void,
    name: *const u8,
    len: usize,
    writable: bool,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the C worker pins the file, name and writable output.
    let rc: Result<()> = unsafe {
        (|| {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let member = Member::claim_file(input, writable)?;
            let held = if writable {
                admit_filesystem_open(&member, name)?
            } else {
                admit_pool_root(&member, name, false)?
            };
            fold::check_custody(&held)?;
            // Release the boxed admission's borrow before publishing ownership.
            drop(held);
            *out = KBox::into_raw(KBox::new(member, GFP_KERNEL)?).cast();
            Ok(())
        })()
    };
    rc.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_release_pool(member: *mut c_void) {
    // SAFETY: registry export owns the unique pointer and there are no borrowers.
    unsafe { drop(KBox::from_raw(member.cast::<Member>())) };
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_open_owned(
    member: *const c_void,
    owner: *mut c_void,
    name: *const u8,
    len: usize,
    key: *const [u8; 32],
    writable: bool,
    out: *mut *mut c_void,
) -> i32 {
    // Construct the guard before any fallible operation. The caller transfers
    // exactly one reservation, including if reading or allocating fails.
    let owned = OwnedMount(owner);
    let rc: Result<()> = unsafe {
        (move || {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let borrowed = member.cast::<Member>();
            let mut started = false;
            let selected = verify_root(
                &*borrowed,
                name,
                &*key,
                writable,
                true,
                (write::Checkpoint::Eligible, &mut started),
            )
            .inspect_err(|_| {
                if started {
                    tidefs_ordinary_owner_require_recovery(owned.0);
                }
            })?;
            let mount = finish_owned_mount(selected, borrowed, owned, name, &*key)?;
            *out = KBox::into_raw(mount).cast();
            Ok(())
        })()
    };
    rc.map_or_else(|e| e.to_errno(), |()| 0)
}

#[inline(never)]
fn finish_owned_mount(
    selected: KBox<VerifiedMount>,
    borrowed: *const Member,
    owned: OwnedMount,
    name: &str,
    key: &[u8; 32],
) -> Result<KBox<Mount>> {
    let (namespace, ranges, writer) = KBox::into_inner(selected);
    let live = writer.map(|writer| Live::for_mount(writer, name)).transpose()?;
    let mut mount = KBox::new(
        Mount {
            namespace,
            ranges,
            borrowed,
            live: UnsafeCell::new(live),
            _member: None,
            _owned: Some(owned),
        },
        GFP_KERNEL,
    )?;
    if let Some(live) = mount.live.get_mut() {
        live.key.copy_from_slice(key);
    }
    Ok(mount)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_open(
    input: *mut c_void,
    name: *const u8,
    len: usize,
    key: *const [u8; 32],
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the synchronous job pins its inputs and owns a writable out slot.
    let rc: Result<()> = unsafe {
        (|| {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let member = Member::claim_file(input, false)?;
            let selected = verify_root(
                &member,
                name,
                &*key,
                false,
                false,
                (write::Checkpoint::Eligible, &mut false),
            )?;
            *out = KBox::into_raw(finish_unowned_mount(selected, member)?).cast();
            Ok(())
        })()
    };
    rc.map_or_else(|e| e.to_errno(), |()| 0)
}

#[inline(never)]
fn finish_unowned_mount(selected: KBox<VerifiedMount>, member: Member) -> Result<KBox<Mount>> {
    let (namespace, ranges, _) = KBox::into_inner(selected);
    Ok(KBox::new(
        Mount {
            namespace,
            ranges,
            borrowed: core::ptr::null(),
            live: UnsafeCell::new(None),
            _member: Some(member),
            _owned: None,
        },
        GFP_KERNEL,
    )?)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_close(mount: *mut c_void) {
    // SAFETY: only the superblock destructor (or failed context) owns this
    // pointer after VFS quiesces. Exactly one close owns the original KBox.
    if !mount.is_null() {
        unsafe { drop(KBox::from_raw(mount.cast::<Mount>())) };
    }
}

impl Mount {
    // C owns the I/O mutex for every call and consumption of borrowed data.
    fn current(&self) -> Result<&namespace::Namespace> {
        let ns = match unsafe { &*self.live.get() } {
            Some(live) if live.writer.is_fenced() => return Err(code::EIO),
            Some(live) => live.current.as_ref().unwrap_or(&self.namespace),
            None => &self.namespace,
        };
        Ok(ns)
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_namespace_ready(mount: *const c_void) -> i32 {
    let state = unsafe { &*mount.cast::<Mount>() };
    state.current().err().map_or(0, |e| e.to_errno())
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_create(
    mount: *const c_void,
    parent: u64,
    name: *const u8,
    len: usize,
    link: *const u8,
    link_len: usize,
    mode: u32,
    uid: u32,
    gid: u32,
    stamp: i64,
    child_out: *mut u64,
    child_attr: *mut namespace::Attr,
    parent_attr: *mut namespace::Attr,
) -> i32 {
    // C pins the inputs and serializes the writer and namespace readers.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            if live.writer.is_fenced() {
                return Err(code::EIO);
            }
            let member = &*state.borrowed;
            let target = str::from_utf8(&live.target).map_err(|_| ordinary::dirty())?;
            let request = create::Create {
                kind: create::Kind::from_mode(mode)?,
                parent,
                name: slice::from_raw_parts(name, len),
                target: if link_len == 0 { &[] } else { slice::from_raw_parts(link, link_len) },
                mode,
                uid,
                gid,
                stamp,
            };
            let mut started = false;
            let operation = (|| {
                let resident = live.current.as_ref().unwrap_or(&state.namespace);
                let (ns, writer) = mutate(
                    member, target, &live.key, Mutation::Create(&request),
                    &mut started, &mut live.frontier, resident,
                )?;
                let child = ns.lookup(parent, request.name)?;
                let attr = ns.attr(child)?;
                let parent_metadata = ns.attr(parent)?;
                live.current = Some(ns);
                live.writer = writer;
                *child_out = child;
                *child_attr = attr;
                *parent_attr = parent_metadata;
                Ok(())
            })();
            if operation.is_err() && started {
                live.frontier = None;
                live.writer.fence();
            }
            operation
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_rename(
    mount: *const c_void,
    parent: u64,
    destination: u64,
    child: u64,
    victim: u64,
    from: *const u8,
    from_len: usize,
    to: *const u8,
    to_len: usize,
    stamp: i64,
    exchange: bool,
    victim_write_access: bool,
    child_attr: *mut namespace::Attr,
    parent_attr: *mut namespace::Attr,
    destination_attr: *mut namespace::Attr,
    victim_attr: *mut namespace::Attr,
) -> i32 {
    // C owns both dentries and holds the mount I/O mutex during publication.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            if live.writer.is_fenced() {
                return Err(code::EIO);
            }
            let member = &*state.borrowed;
            let target = str::from_utf8(&live.target).map_err(|_| ordinary::dirty())?;
            let from = slice::from_raw_parts(from, from_len);
            let to = slice::from_raw_parts(to, to_len);
            let edit = if exchange { rename::NameEdit::Swap { from, to } }
                else { rename::NameEdit::Move { from, to } };
            let request = rename::Rename { parent, destination, child, victim, edit, stamp };
            let resident = live.current.as_ref().unwrap_or(&state.namespace);
            let victim_links = if victim == 0 { 0 } else { resident.attr(victim)?.links() };
            let victim_directory = victim != 0 && resident.inode_kind(victim)? == namespace::DIR;
            let detached = (!exchange && (victim_directory || victim_links == 1))
                .then(|| live.prepare_detach(resident, victim, stamp, victim_directory, victim_write_access))
                .transpose()?;
            let mut started = false;
            let operation = (|| {
                let resident = live.current.as_ref().unwrap_or(&state.namespace);
                let (ns, writer) = mutate(
                    member, target, &live.key, Mutation::Rename(&request),
                    &mut started, &mut live.frontier, resident,
                )?;
                if ns.lookup(destination, to)? != child || ns.lookup(parent, from)? != if exchange { victim } else { 0 }
                {
                    return Err(ordinary::dirty());
                }
                *child_attr = ns.attr(child)?;
                *parent_attr = ns.attr(parent)?;
                if destination != parent {
                    *destination_attr = ns.attr(destination)?;
                }
                if let Some((pin, total, attr)) = detached {
                    if ns.attr(victim).is_ok() {
                        return Err(ordinary::dirty());
                    }
                    *victim_attr = attr;
                    live.detached.insert(pin);
                    live.detached_bytes = total;
                } else if victim != 0 {
                    let attr = ns.attr(victim)?;
                    if attr.links() == 0 || (if exchange { Some(attr.links()) }
                        else { attr.links().checked_add(1) }) != Some(victim_links)
                    {
                        return Err(ordinary::dirty());
                    }
                    *victim_attr = attr;
                }
                live.current = Some(ns);
                live.writer = writer;
                Ok(())
            })();
            if operation.is_err() && started {
                live.frontier = None;
                live.writer.fence();
            }
            operation
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_link(
    mount: *const c_void,
    parent: u64,
    child: u64,
    name: *const u8,
    len: usize,
    stamp: i64,
    child_attr: *mut namespace::Attr,
    parent_attr: *mut namespace::Attr,
) -> i32 {
    // C owns both dentries, holds the I/O mutex and pins the linked inode.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            if live.writer.is_fenced() {
                return Err(code::EIO);
            }
            let member = &*state.borrowed;
            let target = str::from_utf8(&live.target).map_err(|_| ordinary::dirty())?;
            let name = slice::from_raw_parts(name, len);
            let request = rename::Rename {
                parent, destination: parent, child, victim: 0, edit: rename::NameEdit::Insert(name), stamp,
            };
            let mut started = false;
            let operation = (|| {
                let resident = live.current.as_ref().unwrap_or(&state.namespace);
                let links = resident.attr(child)?.links().checked_add(1).ok_or(code::EMLINK)?;
                let (ns, writer) = mutate(
                    member, target, &live.key, Mutation::Rename(&request),
                    &mut started, &mut live.frontier, resident,
                )?;
                let attr = ns.attr(child)?;
                if ns.lookup(parent, name)? != child || attr.links() != links {
                    return Err(ordinary::dirty());
                }
                *child_attr = attr;
                *parent_attr = ns.attr(parent)?;
                live.current = Some(ns);
                live.writer = writer;
                Ok(())
            })();
            if operation.is_err() && started {
                live.frontier = None;
                live.writer.fence();
            }
            operation
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_unlink(
    mount: *const c_void,
    parent: u64,
    child: u64,
    name: *const u8,
    len: usize,
    stamp: i64,
    directory: bool,
    write_access: bool,
    child_attr: *mut namespace::Attr,
    parent_attr: *mut namespace::Attr,
) -> i32 {
    // C pins the victim and samples write access under the mount I/O mutex.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            if live.writer.is_fenced() {
                return Err(code::EIO);
            }
            let resident = live.current.as_ref().unwrap_or(&state.namespace);
            let old_links = resident.attr(child)?.links();
            let keep = !directory && old_links > 1;
            let detached = (!keep)
                .then(|| live.prepare_detach(resident, child, stamp, directory, write_access))
                .transpose()?;
            let member = &*state.borrowed;
            let target = str::from_utf8(&live.target).map_err(|_| ordinary::dirty())?;
            let request = unlink::Unlink {
                parent,
                child,
                directory,
                name: slice::from_raw_parts(name, len),
                stamp,
            };
            let alias = rename::Rename {
                parent, destination: parent, child, victim: 0,
                edit: rename::NameEdit::Remove(request.name), stamp,
            };
            let mut started = false;
            let operation = (|| {
                let resident = live.current.as_ref().unwrap_or(&state.namespace);
                let kind = if keep { Mutation::Rename(&alias) } else { Mutation::Unlink(&request) };
                let (ns, writer) = mutate(
                    member, target, &live.key, kind, &mut started, &mut live.frontier, resident,
                )?;
                if ns.lookup(parent, request.name)? != 0 {
                    return Err(ordinary::dirty());
                }
                *parent_attr = ns.attr(parent)?;
                if let Some((pin, total, attr)) = detached {
                    if ns.attr(child).is_ok() {
                        return Err(ordinary::dirty());
                    }
                    *child_attr = attr;
                    live.detached.insert(pin);
                    live.detached_bytes = total;
                } else {
                    let attr = ns.attr(child)?;
                    if attr.links().checked_add(1) != Some(old_links) {
                        return Err(ordinary::dirty());
                    }
                    *child_attr = attr;
                }
                live.current = Some(ns);
                live.writer = writer;
                Ok(())
            })();
            if operation.is_err() && started {
                live.frontier = None;
                live.writer.fence();
            }
            operation
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_truncate(
    mount: *const c_void, inode: u64, eof: u64, stamp: i64, out: *mut namespace::Attr,
) -> i32 {
    // SAFETY: C pins the inode and mount, owns the inode and I/O locks,
    // checks legal setattr flags and supplies private result storage.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            if live.writer.is_fenced() {
                return Err(code::EIO);
            }
            if live.detached.get(&inode).is_some() {
                return Err(ordinary::unsupported());
            }
            let resident = live.current.as_ref().unwrap_or(&state.namespace);
            let (old, birth, _, _) = resident.truncate_base(inode)?;
            let request = times::Times {
                inode, atime: None, mtime: Some(stamp), ctime: stamp, truncate_birth: Some(birth),
            };
            let resize = growth::Resize { inode, birth, eof, timestamp: stamp };
            let allocated = eof.min(old.size().div_ceil(wire::NATIVE_GROWTH_GRAIN) * wire::NATIVE_GROWTH_GRAIN);
            let edit = if eof == 0 { Mutation::Times(&request) } else { Mutation::Resize(&resize) };
            let member = &*state.borrowed;
            let target = str::from_utf8(&live.target).map_err(|_| ordinary::dirty())?;
            let mut started = false;
            let operation = mutate(
                member, target, &live.key, edit, &mut started,
                &mut live.frontier, resident,
            ).and_then(|(ns, writer)| {
                let (attr, actual_birth, _, _) = ns.truncate_base(inode)?;
                if birth != actual_birth || !old.matches_truncate(&attr, eof, allocated, stamp) {
                    return Err(ordinary::dirty());
                }
                *out = attr;
                live.current = Some(ns);
                live.writer = writer;
                Ok(())
            });
            if operation.is_err() && started {
                live.frontier = None;
                live.writer.fence();
            }
            operation
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_set_times(
    mount: *const c_void, inode: u64, fields: u8, atime: i64, mtime: i64, ctime: i64,
    out: *mut namespace::Attr,
) -> i32 {
    // SAFETY: C pins the inode and mount, owns its I/O mutex and supplies
    // private storage for the result. It has already checked setattr rights.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            if live.writer.is_fenced() {
                return Err(code::EIO);
            }
            if fields == 0 || fields & !3 != 0 || live.detached.get(&inode).is_some() {
                return Err(ordinary::unsupported());
            }
            let resident = live.current.as_ref().unwrap_or(&state.namespace);
            let old = resident.attr(inode)?;
            let request = times::Times {
                inode, atime: (fields & 1 != 0).then_some(atime),
                mtime: (fields & 2 != 0).then_some(mtime), ctime, truncate_birth: None,
            };
            let member = &*state.borrowed;
            let target = str::from_utf8(&live.target).map_err(|_| ordinary::dirty())?;
            let mut started = false;
            let operation = mutate(
                member, target, &live.key, Mutation::Times(&request), &mut started,
                &mut live.frontier, resident,
            ).and_then(|(ns, writer)| {
                let attr = ns.attr(inode)?;
                if !old.matches_set_times(&attr, request.atime, request.mtime, ctime) {
                    return Err(ordinary::dirty());
                }
                *out = attr;
                live.current = Some(ns);
                live.writer = writer;
                Ok(())
            });
            if operation.is_err() && started {
                live.frontier = None;
                live.writer.fence();
            }
            operation
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_evict_detached(mount: *const c_void, n: u64) {
    // C holds the I/O mutex and the inode has lost its final reference.
    let state = unsafe { &*mount.cast::<Mount>() };
    if let Some(live) = unsafe { &mut *state.live.get() } {
        if let Some(pin) = live.detached.remove(&n) {
            live.detached_bytes -= pin.charge;
        }
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_attr(
    mount: *const c_void,
    n: u64,
    out: *mut namespace::Attr,
) -> i32 {
    // SAFETY: the C caller pins the mount and holds its I/O mutex. A
    // writable inode can be evicted and re-instantiated after a checkpoint.
    let state = unsafe { &*mount.cast::<Mount>() };
    let attr = match unsafe { &*state.live.get() } {
        Some(live) if live.writer.is_fenced() => Err(code::EIO),
        Some(live) if live.detached.get(&n).is_some() => live
            .detached
            .get(&n)
            .map(|p| p.attr)
            .ok_or_else(ordinary::dirty),
        Some(live) => live
            .current
            .as_ref()
            .unwrap_or(&state.namespace)
            .attr(n)
            .map(|mut attr| {
                if let Some(timestamp) = live.writer.latest_timestamp(n) {
                    attr.set_write_times(timestamp);
                }
                attr
            }),
        None => state.namespace.attr(n).map(|attr| state.ranges.project_attr(n, attr)),
    };
    match attr {
        Ok(attr) => {
            unsafe { *out = attr };
            0
        }
        Err(e) => e.to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_lookup(
    mount: *const c_void,
    parent: u64,
    name: *const u8,
    len: usize,
    out: *mut u64,
) -> i32 {
    let state = unsafe { &*mount.cast::<Mount>() };
    let name = unsafe { slice::from_raw_parts(name, len) };
    match state.current().and_then(|ns| ns.lookup(parent, name)) {
        Ok(n) => {
            unsafe { *out = n };
            0
        }
        Err(e) => e.to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_dirent(
    mount: *const c_void,
    parent: u64,
    index: usize,
    n: *mut u64,
    kind: *mut u32,
    ptr: *mut *const u8,
) -> i32 {
    let state = unsafe { &*mount.cast::<Mount>() };
    match state.current().and_then(|ns| ns.dirent(parent, index)) {
        Ok(Some((target, ty, name))) => {
            unsafe {
                *n = target;
                *kind = ty;
                *ptr = name.as_ptr();
            }
            name.len() as i32
        }
        Ok(None) => 0,
        Err(e) => e.to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_clean_readonly(mount: *const c_void) -> bool {
    // SAFETY: C calls this only when constructing a read-only superblock.
    let state = unsafe { &*mount.cast::<Mount>() };
    state.ranges.is_empty()
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_selected_extent(
    mount: *const c_void,
    n: u64,
    at: u64,
    begin: *mut u64,
    end: *mut u64,
) -> bool {
    // SAFETY: clean read-only readahead pins the immutable view, and both
    // output pointers refer to disjoint local variables in the adapter.
    let state = unsafe { &*mount.cast::<Mount>() };
    if let Ok(namespace::Segment::Data(extent, _, _)) = state.namespace.select_segment(n, at, 1) {
        if extent.is_selected() {
            unsafe {
                *begin = extent.start;
                *end = extent.start + extent.len as u64;
            }
            return true;
        }
    }
    false
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_link_target(
    mount: *const c_void, n: u64, out: *mut *const u8, len: *mut usize,
) -> i32 {
    // SAFETY: the C caller pins the mount, supplies disjoint local outputs,
    // and holds its I/O mutex until it has copied the borrowed bytes.
    let state = unsafe { &*mount.cast::<Mount>() };
    let rc: Result<()> = (|| {
        let ns = state.current()?; // check the writer fence before consulting any pin
        let live = unsafe { &*state.live.get() }.as_ref();
        let target = match live.and_then(|live| live.detached.get(&n)) {
            Some(Detached { data: DetachedData::Symlink(bytes), .. }) => bytes.as_slice(),
            Some(_) => return Err(ordinary::dirty()),
            None => ns.link_target(n)?,
        };
        unsafe {
            *out = target.as_ptr();
            *len = target.len();
        }
        Ok(())
    })();
    rc.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_segment(
    mount: *const c_void,
    n: u64,
    offset: u64,
    len: usize,
    iter: *mut c_void,
    copied: *mut usize,
) -> isize {
    // SAFETY: C pins the superblock and iterator, owns the writable I/O
    // lock when applicable, and consumes each slice synchronously.
    let state = unsafe { &*mount.cast::<Mount>() };
    let copy = |data: Option<&[u8]>, len: usize| {
        if len != 0 {
            let ptr = data.map_or(core::ptr::null(), |bytes| bytes.as_ptr());
            unsafe { *copied = tidefs_ordinary_copy_segment(iter, ptr, len) };
        }
        len
    };
    let result = (|| {
        match unsafe { &*state.live.get() } {
            Some(live) if live.writer.is_fenced() => Err(code::EIO),
            Some(live) => {
                let (data, len) = match live.detached.get(&n) {
                    Some(pin) => match &pin.data {
                        DetachedData::File(file, _) => namespace::file_segment(file, pin.attr.size(), offset, len),
                        DetachedData::Private(bytes) => {
                            let at = offset.min(pin.attr.size()) as usize;
                            let count = len.min(pin.attr.size() as usize - at);
                            Ok((Some(&bytes[at..at + count]), count))
                        },
                        DetachedData::Directory => return Err(code::EISDIR),
                        DetachedData::Symlink(_) => return Err(code::EINVAL),
                    },
                    None => live.writer.segment(live.current.as_ref().unwrap_or(&state.namespace), n, offset, len),
                }?;
                Ok(copy(data, len))
            }
            None if !state.ranges.is_empty() => {
                let (data, len) = state.ranges.segment(&state.namespace, n, offset, len)?;
                Ok(copy(data, len))
            }
            None => match state.namespace.select_segment(n, offset, len)? {
                namespace::Segment::Zero(len) => Ok(copy(None, len)),
                namespace::Segment::Data(extent, start, len) => {
                    let member = state._member.as_ref().or_else(|| unsafe { state.borrowed.as_ref() })
                        .ok_or_else(ordinary::dirty)?;
                    extent.read_slice(member, start, len, |data| copy(Some(data), len))
                }
            },
        }
    })();
    result.map_or_else(|e: Error| e.to_errno() as isize, |n| n as isize)
}

unsafe extern "C" {
    fn tidefs_ordinary_copy_segment(iter: *mut c_void, data: *const u8, len: usize) -> usize;
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_edit_detached(
    mount: *const c_void,
    inode: u64,
    offset: u64,
    bytes: *const u8,
    len: usize,
    timestamp: u64,
    attr: *mut namespace::Attr,
) -> i32 {
    if timestamp > i64::MAX as u64 {
        return code::EOVERFLOW.to_errno();
    }
    // SAFETY: the C caller pins the inode and buffer under both locks.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            let write = (!bytes.is_null()).then(|| slice::from_raw_parts(bytes, len));
            *attr = live.edit_detached(inode, offset, write, timestamp)?;
            Ok(())
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_write(
    mount: *const c_void,
    inode: u64,
    offset: u64,
    bytes: *const u8,
    len: usize,
    timestamp: u64,
    full_sync: bool,
) -> i32 {
    // SAFETY: the C caller pins the bounded buffer and the exclusive mount
    // reservation, and orders every writer access under its I/O mutex.
    if timestamp > i64::MAX as u64 {
        return code::EOVERFLOW.to_errno();
    }
    let result = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            let member = &*state.borrowed;
            let before = live.current.as_ref().unwrap_or(&state.namespace);
            if let Some(pending_inode) = live.writer.checkpoint_before_overwrite(member, before, inode, offset, len)? {
                live.checkpoint(member, write::Checkpoint::Fsync(pending_inode))?;
            }
            live.quote_overwrite(member, inode)?;
            live.replenish_for_overwrite(member, inode, len)?;
            // The range publisher does not supply an index delta here.
            live.frontier = None;
            live.writer.overwrite(
                member,
                live.current.as_ref().unwrap_or(&state.namespace),
                inode,
                offset,
                slice::from_raw_parts(bytes, len),
                timestamp,
            )?;
            if full_sync {
                // The selected log already carries these data. A failed fold
                // (even before its first write) cannot undo the append. Do
                // not acknowledge or let this owner continue on a data floor.
                if let Err(error) = live.checkpoint(member, write::Checkpoint::Fsync(inode)) {
                    live.writer.fence();
                    return Err(error);
                }
            }
            Ok(())
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_grow(
    mount: *const c_void,
    inode: u64,
    offset: u64,
    bytes: *const u8,
    len: usize,
    timestamp: u64,
    attr: *mut namespace::Attr,
) -> i32 {
    // The C caller serializes I/O and pins the write buffer and inode.
    let result: Result<()> = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            let live = (&mut *state.live.get()).as_mut().ok_or(code::EROFS)?;
            if live.writer.is_fenced() {
                return Err(code::EIO);
            }
            let member = &*state.borrowed;
            let target = str::from_utf8(&live.target).map_err(|_| ordinary::dirty())?;
            let (_, _, prior) = live
                .current
                .as_ref()
                .unwrap_or(&state.namespace)
                .named_growth_base(inode, offset)?;
            let request = growth::Extend {
                inode,
                offset,
                timestamp: timestamp.max(prior),
                bytes: slice::from_raw_parts(bytes, len),
            };
            let mut started = false;
            let operation = (|| {
                let resident = live.current.as_ref().unwrap_or(&state.namespace);
                let (ns, writer) = mutate(
                    member, target, &live.key, Mutation::Grow(&request),
                    &mut started, &mut live.frontier, resident,
                )?;
                *attr = ns.attr(inode)?;
                live.current = Some(ns);
                live.writer = writer;
                Ok(())
            })();
            if operation.is_err() && started {
                live.frontier = None;
                live.writer.fence();
            }
            operation
        })()
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_fsync_file(
    mount: *const c_void,
    inode: u64,
    datasync: bool,
) -> i32 {
    // SAFETY: C pins the superblock and member under the mount I/O mutex.
    let result = unsafe {
        (|| {
            let state = &*mount.cast::<Mount>();
            if let Some(live) = (&mut *state.live.get()).as_mut() {
                if live.writer.needs_checkpoint(inode, datasync)? {
                    live.checkpoint(&*state.borrowed, write::Checkpoint::Fsync(inode))?;
                }
            }
            Ok(())
        })()
    };
    result.map_or_else(|e: kernel::error::Error| e.to_errno(), |()| 0)
}
