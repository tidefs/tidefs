// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Hosted placement of immutable body/receipt pairs on ordinary raw members.

use super::*;
use crate::host_io::{Completion, HostIo, Image, Lane, Offer, Pending, MAX_IMAGE};
use crate::store::{io_error, RawBodyBatch, RawBodyRefill, RawBodySelection, RawHostPrefix};
use std::borrow::Cow;
use std::io;
use std::os::fd::BorrowedFd;

#[cfg(test)]
#[path = "host_body_tests.rs"]
mod tests;

#[path = "host_mirror_file.rs"]
mod mirror;

const GRAPH_PARENTS: usize = 16;
const GRAPH_OBJECTS: usize = Pool::HOST_FILE_LEAVES + GRAPH_PARENTS;
type GraphRow<'a> = (ObjectKey, &'a [u8], &'a [u8]);

// Each leaf and each parent has a distinct durable wire receipt. Build
// those wires once for the graph, including both members of a mirror.
// Only the typed receipts outlive staging. A file parent encodes new
// generations; an already encoded volume map borrows its original bytes.
struct HostGraph<'p> {
    parents: [Cow<'p, [u8]>; GRAPH_PARENTS],
    wires: Vec<u8>,
    end: [usize; GRAPH_OBJECTS],
}

impl HostGraph<'_> {
    fn rows<'a, 'b>(&'a self, receipts: &[PlacementReceipt], leaves: &[(ObjectKey, &'a [u8])], slots: &'b mut [GraphRow<'a>; GRAPH_OBJECTS])
        -> &'b [GraphRow<'a>]
    {
        let mut start = 0;
        for (i, receipt) in receipts.iter().enumerate() {
            let payload = if i < leaves.len() { leaves[i].1 } else { self.parents[i - leaves.len()].as_ref() };
            slots[i] = (receipt.object_key, payload, &self.wires[start..self.end[i]]);
            start = self.end[i];
        }
        &slots[..receipts.len()]
    }
}

/// One live Pool grant and its original provider completion. Reacquire
/// readiness after collection: WRITE may park without a port, then become BARRIER.
#[must_use = "collect or drain the original member write"]
pub struct PendingHostBody {
    owner: Arc<RawMutationGate>,
    host: HostIo,
    posted: Option<PostedBody>,
    // Only the volume parent path owns an unselected install that was
    // never offered as a prior-file dependency.
    private_volume: bool,
    _turn: crate::pool::transactions::InstallTurn,
}

struct PostedBody {
    io: BodyIo,
    class: IoClass,
    receipts: Vec<PlacementReceipt>,
    placement: Placement,
}

enum BodyIo {
    Pending(Pending),
    // Only the disjoint WRITE Install can leave its port before Pool
    // selection. Keep the sealed image (or exact terminal error) here.
    Reaped(Result<Image>),
}

enum Placement {
    Prefix(RawHostPrefix),
    MirrorPrefix(mirror::MirrorPrefix),
    Independent { batch: RawBodyBatch, phase: Phase },
}

enum Phase {
    Install,
    Prepared(RawBodySelection),
    FirstChoice(RawBodySelection),
    SecondChoice(RawBodySelection),
}

/// A fitting file graph could not take one of its original execution
/// ports. This is emitted only before custody transfer. It is not a
/// geometry decline and cannot authorize a different publisher.
#[derive(Clone, Copy, Debug)]
pub struct FileBodyWait(Lane, Option<Lane>);

impl FileBodyWait {
    pub(super) fn new(lane: Lane, alternate: Option<Lane>) -> Self { Self(lane, alternate) }

    pub(super) fn error(self) -> StoreError {
        io_error("reserve hosted file body port", path(), io::Error::new(io::ErrorKind::WouldBlock, self))
    }

    pub fn from_error(error: &StoreError) -> Option<Self> {
        let StoreError::Io { source, .. } = error else { return None; };
        source.get_ref()?.downcast_ref::<Self>().copied()
    }

    /// A retry hint, never a grant. Do not retain an offer during the wait.
    /// Callers already own a bounded retry timer and an original deadline.
    pub fn ready(self, host: &HostIo) -> io::Result<bool> {
        if host.reserve(self.0)?.is_some() { return Ok(true); }
        if let Some(lane) = self.1 { return Ok(host.reserve(lane)?.is_some()); }
        Ok(false)
    }
}

impl std::fmt::Display for FileBodyWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("hosted file body execution port unavailable")
    }
}

impl std::error::Error for FileBodyWait {}

/// Bind an upper dataset identity to a candidate. This weak key cannot
/// hold a range live, reserve a new one, or certify an installation.
#[derive(Debug)]
pub struct PreparingFile(pub(super) crate::store::RawBodyKey);

/// Admission evidence for a private dirty image only. No strong
/// reference, selector authority, reusable credit or new installation.
#[derive(Clone, Debug)]
pub struct BodyWindow(PlacementKey);

#[derive(Clone, Debug)]
enum PlacementKey {
    Install(crate::store::RawBodyKey),
    Prefix(crate::store::PrefixKey),
}

impl BodyWindow {
    pub fn current(&self, pool: &Pool) -> bool {
        if !pool.has_single_raw_checkpoint_inventory()
            || pool.raw_store_mutation_allowed.transition_requires_reopen() { return false; }
        let member = pool.raw_primary_store();
        match &self.0 {
            PlacementKey::Install(key) => member.certify_prior_body(key).is_some(),
            PlacementKey::Prefix(key) => member.current_prefix(key),
        }
    }
}

impl PendingHostBody {
    pub fn buffer_window(&self) -> Option<BodyWindow> {
        let body = self.posted.as_ref()?;
        if !matches!(&body.io, BodyIo::Pending(_)) { return None; }
        Some(BodyWindow(match &body.placement {
            Placement::Independent { batch, phase: Phase::Install } => PlacementKey::Install(batch.prior_key()),
            Placement::Prefix(prefix) => PlacementKey::Prefix(prefix.prefix_key()),
            _ => return None,
        }))
    }

    pub fn preparing_file(&self) -> Option<PreparingFile> {
        let job = self.posted.as_ref()?;
        if matches!(&job.io, BodyIo::Reaped(Err(_))) { return None; }
        match &job.placement {
            Placement::Independent { batch, phase: Phase::Install } => Some(PreparingFile(batch.prior_key())),
            _ => None,
        }
    }

    pub(super) fn volume_host(&self) -> &HostIo { &self.host }

    /// A terminal refusal may leave a private volume install unselected
    /// or a singleton file prefix untouched. A mirrored file writeback
    /// instead owes its accepted cut even if the first leg refused.
    pub fn permits_unpublished_refusal(&self) -> bool {
        self.private_volume || self.posted.as_ref().is_some_and(|job| matches!(job.placement, Placement::Prefix(_)))
    }

    pub fn placement_outstanding(&self) -> bool { self.posted.is_some() }

    pub fn abort_volume(&mut self) {
        if self.posted.is_some() {
            self.owner.fence_transition();
            self.host.disconnect();
        }
    }

    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.completion_readiness().expect("host body has no posted transfer")
    }

    /// Unlike `readiness`, also covers a reaped Install parked without a port.
    pub fn completion_readiness(&self) -> Option<BorrowedFd<'_>> {
        match &self.posted.as_ref()?.io {
            BodyIo::Pending(pending) => Some(pending.readiness()),
            BodyIo::Reaped(_) => None,
        }
    }

    /// Readiness for custody-only collection, even behind an older selector.
    /// Prefix and mirror-prefix requests already own their selecting turn.
    pub fn install_readiness(&self) -> Option<BorrowedFd<'_>> {
        let posted = self.posted.as_ref()?;
        if !matches!(posted.placement, Placement::Independent { phase: Phase::Install, .. }) { return None; }
        self.completion_readiness()
    }

    /// Reap only the disjoint Install without a Pool borrow. `true` means an
    /// exact terminal is retained, not that it succeeded or can be joined.
    /// A matching syscall error stays with the same grant until ordered
    /// collection or safe drain. Unknown custody still fences the owner.
    pub fn reap_install(&mut self) -> Result<bool> {
        let Some(posted) = &mut self.posted else { return Ok(false); };
        if !matches!(posted.placement, Placement::Independent { phase: Phase::Install, .. }) { return Ok(false); }
        let BodyIo::Pending(pending) = &mut posted.io else { return Ok(true); };
        let result = match pending.poll() {
            Ok(None) => return Ok(false),
            Ok(Some(Completion::Done)) => {
                let Some(image) = pending.take_install_witness() else {
                    self.owner.fence_transition();
                    return Err(invalid("missing hosted install image"));
                };
                Ok(image)
            },
            result if pending.terminal() => Err(completion_error(result)),
            result => {
                self.owner.fence_transition();
                return Err(completion_error(result));
            }
        };
        let Placement::Independent { batch, .. } = &posted.placement else { unreachable!("qualified install") };
        batch.acknowledge_install_terminal();
        // Replacing Pending releases only the execution port and permit.
        // Raw range, births, metadata slots, receipts and InstallTurn stay.
        posted.io = BodyIo::Reaped(result);
        Ok(true)
    }

    /// No logical join while another selector owns the authority turn.
    /// This does not suppress physical readiness for `reap_install`.
    pub fn waiting_on_selector(&self) -> bool {
        self.posted.as_ref().is_some_and(|job| matches!(job.placement, Placement::Independent { phase: Phase::Install, .. }))
            && self.owner.host_selecting() && !self.owner.transition_requires_reopen()
    }

    /// Return the original privately placed volume install at deadline.
    /// No Pool borrow is required: this origin cannot certify a prior file,
    /// and the admission gate excludes a new cut across terminal and return.
    /// On refusal leave the complete job in custody for fencing by its owner.
    pub fn drain_volume(&mut self) -> Result<bool> {
        if !self.private_volume || !self.posted.as_ref().is_some_and(|job|
            matches!(job.placement, Placement::Independent { phase: Phase::Install, .. }))
        {
            return Ok(false);
        }
        let host = self.host.clone();
        let transactions = host.transactions();
        let Some(_admission) = transactions.try_buffered_edit() else { return Ok(false); };
        if transactions.checkpoint_active() || self.owner.host_selecting()
            || !self.owner.allows_mutation()
        {
            return Ok(false);
        }
        if !self.reap_install()? { return Ok(false); }
        if host.lost() || !self.owner.allows_mutation() { return Ok(false); }
        // Drop the exact private range/birth with its terminal before
        // releasing the gate. The Store still owns actual range reuse.
        let BodyIo::Reaped(result) = self.posted.take().expect("reaped volume install").io else { unreachable!() };
        result.map(|_| true)
    }

    /// Cancel delivery before any selector has started. Once selecting,
    /// the owner must continue `collect_host_body` even if no reply is due.
    pub fn drain(&mut self) -> Result<bool> {
        let Some(posted) = &self.posted else { return Ok(true); };
        if !matches!(posted.placement, Placement::Independent { phase: Phase::Install, .. }) {
            return Err(invalid("hosted selection must be collected by its Pool"));
        }
        // The volume selector may be relying on this exact live reservation.
        if self.host.transactions().checkpoint_active() && !self.owner.transition_requires_reopen() { return Ok(false); }
        if !self.reap_install()? { return Ok(false); }
        let BodyIo::Reaped(result) = self.posted.take().expect("reaped install").io else { unreachable!() };
        result.map(|_| true)
    }
}

impl Drop for PendingHostBody {
    fn drop(&mut self) {
        if self.posted.is_some() {
            // Even a reaped Install still owns a logical reservation.
            // An unresolved Pending additionally fences new host sends;
            // its SCM_RIGHTS retain the import until quiescent.
            self.owner.fence_transition();
        }
    }
}

// Two maximum leaf/parent graphs and their publication may arrive
// before idle service. Reserve a tranche at admission, not during post.
const GENERATION_RUNWAY: usize = 64;

fn path() -> &'static Path { Path::new("host WRITE/BARRIER lanes") }

fn invalid(reason: &'static str) -> StoreError { StoreError::InvalidOptions { reason } }

fn completion_error(result: io::Result<Option<Completion>>) -> StoreError {
    match result {
        Err(error) => io_error("collect hosted member operation", path(), error),
        Ok(_) => invalid("hosted write did not return its exact terminal status"),
    }
}

/// A retaining singleton inventory turn. Run on the existing management
/// thread, with the original import and maintenance turn still held.
#[must_use = "join the selected retaining refill or fence its import"]
pub struct HostBodyRefill<'t> {
    turn: &'t crate::pool::transactions::CheckpointTurn,
    owner: Arc<RawMutationGate>,
    member: RawBodyRefill,
    epoch: u64,
    generation: u64,
    ceiling: u64,
}

impl HostBodyRefill<'_> {
    pub fn turn(&self) -> &crate::pool::transactions::CheckpointTurn { self.turn }
    /// The runtime identified an isolated root before freezing the turn.
    /// Leave room to admit new file data, without changing its paid floor.
    pub fn share_root_append(&mut self) { self.member.share_append = true; }
    pub fn run(&mut self) -> Result<()> { self.member.run(self.turn) }
}

impl Pool {
    pub fn host_selector_busy(&self) -> bool {
        self.raw_store_mutation_allowed.host_selecting()
            && !self.raw_store_mutation_allowed.transition_requires_reopen()
    }

    /// Only a live, quiescent owner may change the append window. Reserve
    /// selector and receipt space without consuming another writer's floor.
    pub fn warm_host_body(&mut self, floor: u64) -> Result<bool> {
        if self.has_host_mirror_file_layout() { return self.warm_host_mirror_file(floor); }
        if self.read_only || self.host_selector_busy() || !self.has_host_body_layout(IoClass::Data)
            || !self.raw_store_mutation_allowed.allows_mutation()
            || !self.devices[0].store().hosted_runway_quiescent() { return Ok(false); }
        self.ensure_writable("reserve host body workspace")?;
        // A tight old window can prevent the marker even though a newly
        // selected base will fund it. Reprice after the Store's sole fold.
        let prepared = self.devices[0].store_mut().prepare_raw_hosted_runway(MAX_IMAGE, floor)?;
        if self.checkpoint_needs_receipt_refill(GENERATION_RUNWAY / 2) && self.host_receipt_refill_fits(floor) {
            self.reserve_placement_receipt_generations(GENERATION_RUNWAY)?;
            return Ok(true);
        }
        Ok(prepared)
    }

    /// Under the original `HostIo::try_refill()` turn, without claiming
    /// checkpoint WORK. The caller retains that turn across run and join.
    /// A clean refusal leaves receipt/empty-stop work to the cheap path.
    pub fn prepare_host_body_refill<'t>(&mut self, floor: u64, turn: &'t crate::pool::transactions::CheckpointTurn)
        -> Result<Option<HostBodyRefill<'t>>>
    {
        let host = turn.publication_host().filter(|_| turn.permits_follower())
            .ok_or_else(|| invalid("no live turn for retaining refill"))?;
        if !turn.is_maintenance() { return Err(invalid("retaining refill needs a maintenance turn")); }
        self.require_host(host)?;
        if self.read_only || self.host_selector_busy() || !self.has_host_body_layout(IoClass::Data)
            || !self.raw_store_mutation_allowed.allows_mutation() { return Ok(None); }
        self.ensure_writable("reserve retaining hosted refill")?;
        let owner = Arc::clone(&self.raw_store_mutation_allowed);
        let epoch = self.placement_epoch;
        let generation = self.next_placement_receipt_generation;
        let ceiling = self.reserved_placement_receipt_generation_through;
        Ok(self.devices[0].store_mut().prepare_raw_body_refill(floor)?
            .map(|member| HostBodyRefill { turn, owner, member, epoch, generation, ceiling }))
    }

    /// Rejoin only the original member. Neither the old readable locations
    /// nor receipt allocation changes; publish only the new raw frontier.
    pub fn join_host_body_refill(&mut self, job: HostBodyRefill<'_>) -> Result<()> {
        if job.turn.publication_host().is_none() || !Arc::ptr_eq(&job.owner, &self.raw_store_mutation_allowed) || !self.host_selector_busy()
            || !self.has_host_body_layout(IoClass::Data) || self.placement_epoch != job.epoch
            || self.next_placement_receipt_generation != job.generation
            || self.reserved_placement_receipt_generation_through != job.ceiling
        { return Err(invalid("retaining hosted refill lost its Pool owner")); }
        self.devices[0].store_mut().join_raw_body_refill(job.member)
    }

    /// Follow an off-owner retaining cut (or a pre-effect refusal) without
    /// attempting another fold. Mirrors keep their existing cheap work.
    pub fn warm_host_body_without_refill(&mut self, floor: u64, turn: &crate::pool::transactions::CheckpointTurn) -> Result<bool> {
        let host = turn.publication_host().filter(|_| turn.is_maintenance())
            .ok_or_else(|| invalid("lost maintenance marker turn"))?;
        self.require_host(host)?;
        if self.has_host_mirror_file_layout() { return self.warm_host_mirror_file(floor); }
        if self.read_only || self.host_selector_busy() || !self.has_host_body_layout(IoClass::Data)
            || !self.raw_store_mutation_allowed.allows_mutation() { return Ok(false); }
        self.ensure_writable("finish hosted refill reserves")?;
        let stop = self.devices[0].store().hosted_prefix_stop_due();
        let prepared = stop && self.devices[0].store().hosted_runway_quiescent()
            && self.devices[0].store_mut().prepare_hosted_empty_stop()?;
        if self.checkpoint_needs_receipt_refill(GENERATION_RUNWAY / 2) && self.host_receipt_refill_fits(floor) {
            self.reserve_placement_receipt_generations(GENERATION_RUNWAY)?;
            return Ok(true);
        }
        Ok(prepared)
    }

    fn host_receipt_refill_fits(&self, floor: u64) -> bool {
        let store = self.devices[0].store();
        let marker = store.next_receipt_generation_append_cost(RECEIPT_GENERATION_HIGH_WATER_ENCODED_LEN as u64);
        store.pool_member_append_capacity().is_some_and(|(capacity, free)| {
            free.checked_sub(marker).is_some_and(|left| data_append_credit(capacity, left) >= floor)
        })
    }

    /// The low-water quote survives a temporary reader. It authorizes
    /// neither a fold nor a new member write. Exact geometry refusals are
    /// cached at the Store's selector, append offset and protected floor.
    pub fn host_body_pressure(&self, floor: u64) -> bool {
        if self.read_only || self.host_selector_busy() { return false; }
        if self.has_host_mirror_file_layout() { return self.host_mirror_file_pressure(floor); }
        self.has_host_body_layout(IoClass::Data)
            && ((self.checkpoint_needs_receipt_refill(GENERATION_RUNWAY / 2) && self.host_receipt_refill_fits(floor))
                || self.devices[0].store().hosted_runway_due(floor))
    }

    pub fn host_body_refill_due(&self, floor: u64) -> bool {
        if self.has_host_mirror_file_layout() { return self.host_mirror_file_refill_due(floor); }
        self.host_body_pressure(floor) && (self.devices[0].store().hosted_runway_quiescent()
            || self.devices[0].store().hosted_retaining_refill_eligible(floor))
    }

    /// One fresh derivative pair may be due *after* the canonical
    /// selection. Do not treat it as a pre-selection dependency. Leave
    /// enough receipt generations for the entire cut, at most one
    /// disjoint three-object transfer, and this one remaining append.
    pub fn quote_hosted_post_selection_pair(&self, key: ObjectKey, len: u64, dependencies: usize)
        -> Result<Option<u64>>
    {
        if !self.has_host_body_layout(IoClass::Data) || len > 4096
            || key == Self::canonical_root_key() || self.raw_singleton_has_subject_handoff(key)
            || !self.replacement_generations_fit(dependencies.saturating_add(5))
            || !self.devices[0].store().raw_body_slots_available(key, placement_receipt_object_key(key))
        { return Ok(None); }
        self.data_object_append_cost(len).map(Some)
    }

    fn has_host_body_layout(&self, class: IoClass) -> bool {
        matches!(class, IoClass::Data | IoClass::Metadata)
            && self.has_single_raw_checkpoint_inventory()
            && self.class_map.get(class) == [0]
            && self.devices[0].is_online_direct_member()
            && self.config.devices.first().is_some_and(|member| {
                member.encryption.is_none() && member.compression.is_none()
            })
            && self.persisted_label_epoch == Some(self.placement_epoch)
            && !self.missing_member_rebuild_active
            && !self.missing_member_rebuild_only
            && self.properties.low_watermark_bytes == 0
    }

    /// Issue one body and its actual Pool placement receipt on the shared
    /// WRITE service. `None` is only a refusal before provider custody.
    pub fn post_host_body(
        &mut self, host: &HostIo, class: IoClass, key: ObjectKey, payload: &[u8],
    ) -> Result<Option<PendingHostBody>> {
        self.post_host_objects(host, class, &[(key, payload)], &[], None, |_, _| -> Vec<u8> { unreachable!() })
    }

    /// Post one or two new immutable leaves plus their dependent parent.
    /// `encode` receives the actual reserved generations in input order.
    /// The caller still owns namespace reachability/canonical publication.
    pub fn post_host_body_with_parent<'p, P: Into<Cow<'p, [u8]>>>(
        &mut self, host: &HostIo, leaves: &[(ObjectKey, &[u8])], parent_key: ObjectKey,
        encode: impl FnOnce(&[PrepublicationLeaf]) -> P,
    ) -> Result<Option<PendingHostBody>> {
        if !(1..=2).contains(&leaves.len()) { return Ok(None); }
        let parent = PrepublicationParent { key: parent_key, leaves: 0..leaves.len() };
        let mut encode = Some(encode);
        let mut posted = self.post_host_objects(host, IoClass::Data, leaves, &[parent], None,
            |_, rows| encode.take().expect("one immutable parent")(rows))?;
        if let Some(body) = &mut posted { body.private_volume = true; }
        Ok(posted)
    }

    /// One fixed wire budget for a single-file prefix, including a
    /// parent with no leaves when all covered rows are verified holes.
    pub const HOST_FILE_LEAVES: usize = 16;

    /// The file's grant has already been pinned. It can cover one whole
    /// append at the current frontier, never a later offset inside replay.
    /// A qualified mirror spends this same replica-equivalent grant on both
    /// current frontiers and never uses the singleton's detached fallback.
    pub fn post_host_file_batch(
        &mut self, host: &HostIo, leaves: &[(ObjectKey, &[u8])], parent: ObjectKey,
        prefix_credit: u64, encode: impl FnOnce(&[PrepublicationLeaf]) -> Vec<u8>,
    ) -> Result<Option<PendingHostBody>> {
        if leaves.len() > Self::HOST_FILE_LEAVES { return Ok(None); }
        if self.devices.len() == 2 {
            return self.post_host_mirror_file(host, leaves, parent, prefix_credit, encode);
        }
        let parent = PrepublicationParent { key: parent, leaves: 0..leaves.len() };
        let mut encode = Some(encode);
        self.post_host_objects(host, IoClass::Data, leaves, &[parent], Some(&[prefix_credit]),
            |_, rows| encode.take().expect("one funded parent")(rows))
    }

    /// One already-admitted group, not a collection window. The range of
    /// leaves for each file is paid only by that file's claim. No siblings
    /// contribute their root reserves. The Store chooses between one
    /// contiguous prefix and a bounded independent inventory delta.
    pub fn post_host_file_group(
        &mut self, host: &HostIo, leaves: &[(ObjectKey, &[u8])], parents: &[PrepublicationParent],
        paid: &[u64], encode: impl FnMut(usize, &[PrepublicationLeaf]) -> Vec<u8>,
    ) -> Result<Option<PendingHostBody>> {
        if !(2..=16).contains(&parents.len()) || parents.len() != paid.len() { return Ok(None); }
        let mut cursor = 0;
        for parent in parents {
            if parent.leaves.start != cursor || parent.leaves.end < cursor || parent.leaves.end > cursor + 1 {
                return Ok(None);
            }
            cursor = parent.leaves.end;
        }
        if cursor != leaves.len() || self.host_selector_busy() { return Ok(None); }
        self.post_host_objects(host, IoClass::Data, leaves, parents, Some(paid), encode)
    }

    fn post_host_objects<'p, P: Into<Cow<'p, [u8]>>>(
        &mut self, host: &HostIo, class: IoClass, leaves: &[(ObjectKey, &[u8])], parents: &[PrepublicationParent],
        prefix_credit: Option<&[u64]>, encode: impl FnMut(usize, &[PrepublicationLeaf]) -> P,
    ) -> Result<Option<PendingHostBody>> {
        self.require_host(host)?;
        self.ensure_writable_owner("post hosted raw bodies")?;
        if !self.has_host_body_layout(class) || !self.raw_store_mutation_allowed.allows_mutation() {
            return Ok(None);
        }
        let count = leaves.len() + parents.len();
        let follower = host.transactions().checkpoint_active();
        let turn = if follower {
            // No volume, bare object, multi-file prefix or mirror may
            // pass a selecting checkpoint. Store admission additionally
            // checks its exact exclusion, reserved births and paid range.
            if !self.host_selector_busy() || parents.len() != 1 || prefix_credit.is_none()
                || count > 3 || class != IoClass::Data { return Ok(None); }
            host.transactions().begin_install(super::transactions::Placement::Follower)
        } else { host.transactions().begin_install(super::transactions::Placement::Independent) };
        let Some(turn) = turn else { return Ok(None); };
        let store = self.devices[0].store();
        if !self.fresh_graph_names(leaves, parents, &[0]) { return Ok(None); }
        if leaves.iter().any(|(_, bytes)| bytes.len() >= MAX_IMAGE) { return Ok(None); }
        let mut credit = match self.batch_member_credit_at(class, &[0], count, false, true) {
            Ok(credit) => credit,
            Err(StoreError::NoSpace) => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some((capacity, free)) = store.pool_member_append_capacity() else { return Ok(None); };
        let Some(credit_left) = credit.get_mut(&0) else { return Ok(None); };
        *credit_left = (*credit_left).min(data_append_credit(capacity, free));
        // A foreground refusal must not first write a high-water marker.
        // Preview the exact generations without consuming them; while the
        // Pool is borrowed exclusively the next ticket cannot move.
        let first_generation = self.next_placement_receipt_generation;
        let Some(next_generation) = first_generation.checked_add(count as u64) else { return Ok(None); };
        if first_generation == 0 || next_generation - 1 > self.reserved_placement_receipt_generation_through {
            return Ok(None);
        }
        self.validate_receipt_generation_high_water()?;
        let Some((receipts, graph)) = self.plan_host_graph(class, &[0], credit, leaves, parents, encode)?
            else { return Ok(None); };
        let mut slots = [(ObjectKey::default(), &[][..], &[][..]); GRAPH_OBJECTS];
        let objects = graph.rows(&receipts, leaves, &mut slots);
        // Avoid paying two unrelated inventory barriers on a lone strict
        // close. Ordinary contiguous prepublication is already replayable
        // from the settled window. A prefix is never itself a checkpoint.
        let mut prefix_wait = false;
        if let Some(paid) = prefix_credit {
            // Independent placement has its own protected workspace, not a
            // waiver of the file's individual payload and receipt price.
            if parents.len() != paid.len() { return Err(invalid("host file funding arity")); }
            let store = self.devices[0].store();
            let mut bytes = 0u64;
            for (index, (parent, &limit)) in parents.iter().zip(paid).enumerate() {
                let mut cost = 0u64;
                for slot in parent.leaves.clone().chain(std::iter::once(leaves.len() + index)) {
                    let (_, payload, wire) = objects[slot];
                    cost = cost.checked_add(store.payload_append_cost(payload.len() as u64))
                        .and_then(|n| n.checked_add(store.payload_append_cost(wire.len() as u64)))
                        .ok_or(StoreError::NoSpace)?;
                }
                if cost > limit { return Ok(None); }
                bytes = bytes.checked_add(cost).ok_or(StoreError::NoSpace)?;
            }
            if let Some(start) = store.host_prefix_offset(bytes)
                .filter(|_| bytes <= data_append_credit(capacity, free)
                    && bytes < MAX_IMAGE as u64 && !self.raw_store_mutation_allowed.host_selecting())
            {
                if let Some(offer) = host.reserve(Lane::Barrier).map_err(|error| {
                    self.raw_store_mutation_allowed.fence_transition();
                    io_error("reserve hosted append barrier", path(), error)
                })? {
                    let first = store.raw_member_next_record().ok_or_else(|| invalid("missing raw close frontier"))?;
                    self.close_joined_rebuild_reader();
                    // No retry after staging, even if a transport refuses the
                    // send: the in-core sequence allocator has advanced.
                    let result = (|| {
                        let prefix = self.devices[0].store_mut().stage_host_prefix(start, bytes, first, objects)?;
                        if !self.raw_store_mutation_allowed.begin_host_selection() {
                            return Err(invalid("hosted prefix lost its exact append turn"));
                        }
                        let pending = prefix.post(offer, path())?;
                        self.next_placement_receipt_generation = next_generation;
                        Ok(PendingHostBody {
                            owner: Arc::clone(&self.raw_store_mutation_allowed), host: host.clone(),
                            posted: Some(PostedBody { io: BodyIo::Pending(pending), class, receipts, placement: Placement::Prefix(prefix) }),
                            private_volume: false,
                            _turn: turn,
                        })
                    })();
                    if result.is_err() { self.raw_store_mutation_allowed.fence_transition(); }
                    return result.map(Some);
                }
                // No custody was transferred. A small group may use its
                // independent runway without waiting on this BARRIER port.
                let wait = FileBodyWait::new(Lane::Barrier, None);
                if parents.len() == 1 { return Err(wait.error()); }
                prefix_wait = true;
            }
        }
        let no_detached = || if prefix_wait {
            Err(FileBodyWait::new(Lane::Barrier, None).error())
        } else { Ok(None) };
        if objects.len() > LocalObjectStore::MAX_RAW_BODY_OBJECTS
            || LocalObjectStore::raw_body_batch_image_bytes(objects)? > MAX_IMAGE as u64
        { return no_detached(); }
        let Some(offer) = host.reserve(Lane::Write).map_err(|error| {
            self.raw_store_mutation_allowed.fence_transition();
            io_error("reserve hosted member install", path(), error)
        })? else {
            if prefix_credit.is_some() {
                return Err(FileBodyWait::new(Lane::Write, prefix_wait.then_some(Lane::Barrier)).error());
            }
            return Ok(None);
        };
        let Some(batch) = self.devices[0].store_mut().reserve_raw_body_batch(objects)? else { return no_detached(); };
        let sealed = Image::from_slices(&batch.parts(objects));
        let image = match sealed {
            Ok(image) => image,
            Err(error) => {
                self.devices[0].store_mut().cancel_unsent_raw_body(batch)?;
                return Err(io_error("seal hosted member install image", path(), error));
            }
        };
        let pending = match batch.post_install(offer, image) {
            Ok(pending) => pending,
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                self.devices[0].store_mut().cancel_unsent_raw_body(batch)?;
                return Ok(None);
            }
            Err(error) => {
                self.raw_store_mutation_allowed.fence_transition();
                return Err(io_error("post hosted member install", path(), error));
            }
        };
        if follower && !turn.record_follower(count) {
            self.raw_store_mutation_allowed.fence_transition();
            return Err(invalid("disjoint body lost its exact checkpoint ticket"));
        }
        // The weak key is not a certificate. Only after a preceding
        // selector releases, and only for the sole unfinished WRITE, may
        // the Store certify it under the new physical frontier.
        if prefix_credit.is_some() && parents.len() == 1 {
            self.prior_file = Some(batch.prior_key());
        }
        self.next_placement_receipt_generation = next_generation;
        Ok(Some(PendingHostBody {
            owner: Arc::clone(&self.raw_store_mutation_allowed), host: host.clone(),
            posted: Some(PostedBody { io: BodyIo::Pending(pending), class, receipts, placement: Placement::Independent { batch, phase: Phase::Install } }),
            private_volume: false,
            _turn: turn,
        }))
    }

    fn fresh_graph_names(&self, leaves: &[(ObjectKey, &[u8])], parents: &[PrepublicationParent],
        members: &[usize]) -> bool
    {
        if leaves.len() > Self::HOST_FILE_LEAVES || parents.len() > GRAPH_PARENTS { return false; }
        let mut names = [ObjectKey::default(); 2 * GRAPH_OBJECTS];
        let mut used = 0;
        for key in leaves.iter().map(|row| row.0).chain(parents.iter().map(|row| row.key)) {
            let copy = placement_receipt_object_key(key);
            if key == Self::canonical_root_key() || crate::is_pool_placement_scan_internal_key(key)
                || crate::store::is_pool_pending_deletion_key(key)
                || (if members.len() == 1 { self.raw_singleton_has_subject_handoff(key) }
                    else { self.raw_mirror_split_omission(key).is_some() })
                || members.iter().any(|&i| !self.devices[i].store().raw_body_slots_available(key, copy))
            { return false; }
            names[used] = key;
            names[used + 1] = copy;
            used += 2;
        }
        names[..used].sort_unstable();
        !names[..used].windows(2).any(|pair| pair[0] == pair[1])
    }

    fn plan_host_graph<'p, P: Into<Cow<'p, [u8]>>>(&self, class: IoClass, members: &[usize], mut credit: BTreeMap<usize, u64>,
        leaves: &[(ObjectKey, &[u8])], parents: &[PrepublicationParent],
        mut encode: impl FnMut(usize, &[PrepublicationLeaf]) -> P,
    ) -> Result<Option<(Vec<PlacementReceipt>, HostGraph<'p>)>> {
        let count = leaves.len() + parents.len();
        let mut receipts = Vec::with_capacity(count);
        let first = self.next_placement_receipt_generation;
        let mut witnesses = [PrepublicationLeaf { generation: 0, checksum: crate::IntegrityDigest64(0) }; Self::HOST_FILE_LEAVES];
        for (i, &(key, bytes)) in leaves.iter().enumerate() {
            let Some(receipt) = self.plan_hosted_object(class, key, bytes, members, &mut credit, first + i as u64)?
                else { return Ok(None); };
            if !parents.is_empty() {
                witnesses[i] = PrepublicationLeaf { generation: receipt.generation, checksum: crate::store::checksum64(bytes) };
            }
            receipts.push(receipt);
        }
        let mut parent_bytes = [const { Cow::Borrowed(&[] as &[u8]) }; GRAPH_PARENTS];
        for (index, parent) in parents.iter().enumerate() {
            let bytes = encode(index, &witnesses[parent.leaves.clone()]).into();
            let generation = first + receipts.len() as u64;
            let Some(receipt) = self.plan_hosted_object(class, parent.key, &bytes, members, &mut credit, generation)?
                else { return Ok(None); };
            receipts.push(receipt);
            parent_bytes[index] = bytes;
        }
        let mut len = 0;
        for receipt in &receipts {
            let replay = receipt.planner_replay_receipt.as_ref().ok_or_else(|| invalid("missing hosted replay receipt"))?;
            len += PlacementReceipt::wire_size(receipt.targets.len() as u64, replay.targets.len() as u64,
                replay.policy.encoded_len() as u64) as usize;
        }
        let mut wires = Vec::with_capacity(len);
        let mut end = [0; GRAPH_OBJECTS];
        for (i, receipt) in receipts.iter().enumerate() {
            receipt.append_wire(&mut wires)?;
            end[i] = wires.len();
        }
        Ok(Some((receipts, HostGraph { parents: parent_bytes, wires, end })))
    }

    pub(super) fn plan_hosted_object(
        &self, class: IoClass, key: ObjectKey, bytes: &[u8], members: &[usize],
        credit: &mut BTreeMap<usize, u64>, generation: u64,
    ) -> Result<Option<PlacementReceipt>> {
        if bytes.len() >= MAX_IMAGE { return Ok(None); }
        let mut receipt = match self.plan_pool_wide_placement_with_credit(class, key, bytes.len(), members, credit, false) {
            Ok(receipt) => receipt,
            Err(StoreError::NoSpace) => return Ok(None),
            Err(error) => return Err(error),
        };
        if !self.hosted_exact_targets(&receipt, members) { return Err(invalid("hosted install target changed")); }
        for &idx in members {
            let spent = self.devices[idx].payload_append_cost(bytes.len() as u64);
            let left = credit.get_mut(&idx).ok_or_else(|| invalid("hosted member lacks append credit"))?;
            let Some(remaining) = left.checked_sub(spent) else { return Ok(None); };
            *left = remaining;
        }
        receipt.generation = generation;
        receipt.payload_digest = digest32(bytes);
        for target in &mut receipt.targets { target.stored_digest = receipt.payload_digest; }
        self.validate_placement_receipt_publication(&receipt, ReceiptPublicationDurability::PreflightedAbsentBatch)?;
        Ok(Some(receipt))
    }

    fn hosted_exact_targets(&self, receipt: &PlacementReceipt, members: &[usize]) -> bool {
        receipt.targets.len() == members.len()
            && members.iter().all(|&idx| receipt.targets.iter()
                .any(|target| self.resolve_receipt_target(target) == Some(idx)))
    }

    /// Rejoin only this live Pool's grant. A WRITE completion permits the
    /// prepared barrier, not a reply. This returns the last (parent) receipt
    /// only after the funded prefix or both independent selector copies
    /// and every exact frame have verified.
    pub fn collect_host_body(&mut self, body: &mut PendingHostBody) -> Result<Option<PlacementReceipt>> {
        self.collect_host_graph(body).map(|graph| graph.and_then(|mut receipts| receipts.pop()))
    }

    /// Return all placements in leaf-then-parent order. The grant remains
    /// live while even one physical stage is unconfirmed.
    pub fn collect_host_graph(&mut self, body: &mut PendingHostBody) -> Result<Option<Vec<PlacementReceipt>>> {
        if !Arc::ptr_eq(&body.owner, &self.raw_store_mutation_allowed) {
            return Err(invalid("hosted install belongs to another Pool owner"));
        }
        let posted = body.posted.as_ref().ok_or_else(|| invalid("hosted install is already joined"))?;
        let install = matches!(posted.placement, Placement::Independent { phase: Phase::Install, .. });
        let mut first_barrier = None;
        if install {
            // Collect the original terminal before asking for selection.
            // Re-entry on a retained result never polls the socket twice.
            if !body.reap_install()? || body.waiting_on_selector() { return Ok(None); }
            if !self.raw_store_mutation_allowed.transition_requires_reopen() {
                first_barrier = body.host.reserve(Lane::Barrier).map_err(|error| {
                    self.raw_store_mutation_allowed.fence_transition();
                    io_error("reserve hosted selection barrier", path(), error)
                })?;
                if first_barrier.is_none() { return Ok(None); }
            }
        } else {
            let posted = body.posted.as_mut().expect("posted selector");
            let BodyIo::Pending(pending) = &mut posted.io else { unreachable!("selector is never reaped") };
            match pending.poll() {
                Ok(None) => return Ok(None),
                Ok(Some(Completion::Done)) => {}
                Err(_) if pending.refused_prefix()
                    && match &posted.placement {
                        Placement::Prefix(_) => true,
                        Placement::MirrorPrefix(mirror) => mirror.awaiting_first(),
                        Placement::Independent { .. } => false,
                    } => {
                    let PostedBody { io, placement, receipts, .. } = body.posted.take().expect("terminal prefix");
                    let BodyIo::Pending(terminal) = io else { unreachable!("posted prefix") };
                    let members = if matches!(&placement, Placement::MirrorPrefix(_)) { 2 } else { 1 };
                    let cancelled = (|| {
                        self.ensure_writable_owner("undo unwritten prefix")?;
                        if body.host.lost() { return Err(invalid("unwritten prefix lost its original host")); }
                        match placement {
                            Placement::Prefix(prefix) => {
                                let member = self.devices[0].store_mut();
                                let unwritten = member.verify_unwritten_host_prefix(prefix, Some(&terminal))?;
                                if body.host.lost() { return Err(invalid("unwritten prefix lost its original host")); }
                                member.release_unwritten_host_prefix(unwritten)?;
                            }
                            Placement::MirrorPrefix(mirror) => {
                                self.cancel_unwritten_host_mirror(&body.host, mirror, &receipts, &terminal)?;
                            }
                            Placement::Independent { .. } => unreachable!("posted prefix"),
                        }
                        self.raw_store_mutation_allowed.finish_host_selection();
                        Ok::<_, StoreError>(())
                    })();
                    if cancelled.is_err() {
                        for member in self.devices.iter_mut().take(members) {
                            member.store_mut().fence_raw_checkpoint_predecessor();
                        }
                        self.raw_store_mutation_allowed.fence_transition();
                    }
                    cancelled?;
                    // This is a consumed write failure, not an unsupported
                    // attempt and not permission to reissue the same body.
                    return Err(io_error("write hosted prefix", path(), io::ErrorKind::Other.into()));
                }
                result => {
                    let error = completion_error(result);
                    self.raw_store_mutation_allowed.fence_transition();
                    if pending.terminal() { body.posted.take(); }
                    return Err(error);
                }
            }
        }
        let PostedBody { io, placement, class, receipts } = body.posted.take().expect("terminal hosted operation");
        let (witness, previous) = match io {
            BodyIo::Reaped(result) => (Some(result?), None),
            BodyIo::Pending(pending) => (None, Some(pending)),
        };
        let result = (|| {
            self.ensure_writable_owner("select hosted raw bodies")?;
            let (batch, phase) = match placement {
                Placement::Prefix(prefix) => {
                    if !self.host_selector_busy() || !self.has_host_body_layout(class)
                        || receipts.iter().any(|receipt| receipt.epoch != self.placement_epoch
                            || self.resolve_receipt_target(&receipt.targets[0]) != Some(0)
                            || self.raw_singleton_has_subject_handoff(receipt.object_key))
                    { return Err(invalid("hosted append lost its placement authority")); }
                    self.devices[0].store_mut().finish_host_prefix(prefix)?;
                    self.raw_store_mutation_allowed.finish_host_selection();
                    self.validate_receipt_generation_high_water()?;
                    self.ensure_writable_owner("finish hosted append")?;
                    return Ok(Some(receipts));
                }
                Placement::MirrorPrefix(mirror) => {
                    let previous = previous.ok_or_else(|| invalid("missing hosted mirror barrier lease"))?;
                    return self.advance_host_mirror(body, mirror, receipts, previous);
                }
                Placement::Independent { batch, phase } => (batch, phase),
            };
            let (phase, offer, barrier) = match phase {
                Phase::Install => {
                    if !self.has_host_body_layout(class) || receipts.iter().any(|receipt| {
                        receipt.epoch != self.placement_epoch || self.resolve_receipt_target(&receipt.targets[0]) != Some(0)
                            || self.raw_singleton_has_subject_handoff(receipt.object_key)
                    }) {
                        return Err(invalid("hosted install lost its Pool placement grant"));
                    }
                    self.validate_receipt_generation_high_water()?;
                    if !self.raw_store_mutation_allowed.begin_host_selection() {
                        return Err(invalid("hosted install lost its selector ticket"));
                    }
                    let image = witness.as_deref().ok_or_else(|| invalid("missing hosted install image"))?;
                    let (selection, plan) = self.devices[0].store_mut().stage_raw_body_batch(&batch, image)?;
                    (Phase::Prepared(selection), first_barrier.ok_or_else(|| invalid("missing prepared barrier grant"))?, plan)
                }
                Phase::Prepared(selection) => {
                    let plan = self.devices[0].store().raw_body_choice(&batch, &selection, false)?;
                    let offer = continue_body_barrier(previous)?;
                    (Phase::FirstChoice(selection), offer, plan)
                }
                Phase::FirstChoice(selection) => {
                    let plan = self.devices[0].store().raw_body_choice(&batch, &selection, true)?;
                    let offer = continue_body_barrier(previous)?;
                    (Phase::SecondChoice(selection), offer, plan)
                }
                Phase::SecondChoice(selection) => {
                    self.devices[0].store_mut().finish_raw_body_batch(&batch, selection)?;
                    self.raw_store_mutation_allowed.finish_host_selection();
                    self.ensure_writable_owner("complete hosted raw bodies")?;
                    if self.devices[0].store().hosted_delta_pressure() { body.host.transactions().request_refill(); }
                    return Ok(Some(receipts));
                }
            };
            let pending = barrier.post(offer, batch.file(), witness.map(|image| (batch.offset(), image)))
                .map_err(|error| io_error("post hosted selection barrier", path(), error))?;
            body.posted = Some(PostedBody { io: BodyIo::Pending(pending), class, receipts, placement: Placement::Independent { batch, phase } });
            Ok(None)
        })();
        if result.is_err() { self.raw_store_mutation_allowed.fence_transition(); }
        if let Ok(Some(rows)) = &result {
            let half = GENERATION_RUNWAY / 2;
            // Signal the threshold crossing, not every frame thereafter.
            if self.checkpoint_needs_receipt_refill(half)
                && !self.checkpoint_needs_receipt_refill(half.saturating_sub(rows.len()))
            { body.host.transactions().request_refill(); }
        }
        result
    }

}

fn continue_body_barrier(previous: Option<Pending>) -> Result<Offer> {
    previous.ok_or_else(|| invalid("missing hosted selection barrier lease"))?
        .continue_barrier().map_err(|error| io_error("advance hosted selection barrier", path(), error))
}
