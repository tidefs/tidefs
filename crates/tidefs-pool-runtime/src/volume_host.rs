// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A bounded mounted request keeps its export borrow across both
//! member turns. Neither the host nor the caller may select another root.
use super::*;
use std::cell::Cell;
use std::task::Poll;
use std::time::Instant;
#[cfg(test)]
use std::time::Duration;
use tidefs_local_object_store::{host_io::{HostIo, ProjectedRead, ReadScratch}, pool::{HostedVolumeNodeBounds, HostedVolumeReads, RawProtectionIdentity}};

const NODE_BOUNDS: HostedVolumeNodeBounds = HostedVolumeNodeBounds {
    branch: volume_map_wire::map_len(256),
    leaf: volume_map_wire::leaf_len(volume_ranges::BLOCKS as u64),
};

// Two retained/decoded leaves plus room for the branch and bounded
// role/rows/receipt vectors. Member-frame leases cover their own images;
// this debit is for the plan, consumers' scratch and the final reply.
const VOLUME_PLAN_BYTES: u64 = 2 * NODE_BOUNDS.leaf + NODE_BOUNDS.branch
    + 2 * volume_ranges::BLOCKS as u64 * std::mem::size_of::<volume_ranges::Span>() as u64 + 64 * 1024;

fn volume_read_workspace(len: usize) -> u64 {
    // Representation is not known before reading the map. A selected
    // compatibility span can require a full allocation, with its mirror,
    // even for a short request. Only one span is loaded at a time.
    let blocks = len.div_ceil(volume_ranges::BLOCK);
    let binding = std::mem::size_of::<(ObjectKey, [u8; 32], u64)>();
    let semantic = blocks * (binding + std::mem::size_of::<VolumeReadSlice>());
    VOLUME_PLAN_BYTES + 2 * VOLUME_CHUNK_SIZE as u64 + len as u64
        + semantic as u64 + HostedVolumeReads::binding_workspace(blocks)
}

#[must_use]
enum HostedReadPreflight<T> {
    Ready(T),
    BusyUnposted,
    StaleView,
    Unsupported,
}

fn timeout() -> PoolRuntimeError {
    PoolRuntimeError::Store(StoreError::Io {
        operation: "hosted volume read deadline",
        path: PathBuf::new(),
        source: std::io::ErrorKind::TimedOut.into(),
    })
}

fn refused() -> PoolRuntimeError {
    PoolRuntimeError::InvalidVolume("hosted volume request has no exact current member view")
}

impl PoolVolume {
    /// Validate the writable export before lending a private write image.
    /// The normal edit admission must still run after the owner rejoins.
    pub fn check_hosted_write(&self, runtime: &PoolRuntime, start: u64, len: usize) -> Result<()> {
        self.check_hosted_view(runtime)?;
        match runtime.volume_staging_route(self.hosted_write_can_prepare_private(start, len)) {
            Poll::Ready(true) => {
                runtime.ensure_external_mutation_authority("volume input")?;
                self.check_volume_predecessor(runtime, false)?;
            }
            Poll::Ready(false) => self.check_flush_predecessor(runtime, false)?,
            Poll::Pending => return Err(PoolRuntimeError::volume_selector_busy()),
        }
        let block = self.root.geometry.block_size_bytes as usize;
        if len == 0 || len % block != 0 {
            return Err(PoolRuntimeError::InvalidVolume("write payload must contain whole nonempty blocks"));
        }
        self.check_range(start, u64::try_from(len / block).map_err(|_| PoolRuntimeError::Bounds)?)
    }

    /// A nomination from the exclusively borrowed export, not a grant.
    /// A different owner turn still has to recheck authority and debit.
    pub fn hosted_write_can_prepare_private(&self, start: u64, len: usize) -> bool {
        len % volume_ranges::BLOCK == 0
            && self.bounded_leaf_ranges(start, (len / volume_ranges::BLOCK) as u64)
                .is_some_and(|ranges| self.hosted_write_leaves_private(&ranges))
    }

    fn hosted_write_leaves_private(&self, ranges: &[VolumeLeafRange; 2]) -> bool {
        self.root.map_root.is_none() || ranges.iter().all(|range| range.count == 0 || self.dirty_ranges.contains_key(&range.index))
    }

    pub fn check_hosted_view(&self, runtime: &PoolRuntime) -> Result<()> {
        self.claim.check_owner(runtime, self.dataset_id)?;
        if runtime.publication_requires_reopen() || runtime.pool().mutation_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        if self.export_pin.as_ref().is_none_or(|pin| pin.dataset_id != self.dataset_id
            || !Arc::ptr_eq(&pin.owner, &runtime.active_volume_exports))
            || runtime.dataset_root(self.dataset_id) != Some(self.committed_reference)
        {
            return Err(PoolRuntimeError::StaleVolumeHandle(self.dataset_id));
        }
        Ok(())
    }

    /// Pin only the committed map evidence. A disjoint hosted read may
    /// proceed while another publisher owns the canonical turn; an active
    /// standalone pin drain, an excluded birth or a busy pin never may.
    pub fn pin_hosted_flush_map(&self, runtime: &PoolRuntime, host: &HostIo)
        -> Result<Poll<Option<PinnedLocalFlushMap>>>
    {
        let limit = PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS;
        let Some(plan) = self.plan_local_flush_map_view(runtime, limit) else { return Ok(Poll::Ready(None)); };
        let pool = runtime.pool();
        if !(runtime.can_protect_coupled_raw_root() && pool.hosted_volume_read_layout_supported())
            || pool.hosted_selection_pending()
        {
            return Ok(Poll::Ready(None));
        }
        self.check_hosted_view(runtime)?;
        self.check_volume_predecessor(runtime, false)?;
        runtime.ensure_external_mutation_authority("prepare hosted volume flush")?;
        pool.require_host(host)?;
        if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if runtime.standalone_checkpoint_closed() || !pool.hosted_volume_evidence_available() {
            return Ok(Poll::Pending);
        }
        let max_node_len = tidefs_local_object_store::pool::DETACHED_MEMBER_METADATA_LIMIT;
        let reference = plan.map;
        if runtime.publisher.idle() && !pool.host_selector_busy() {
            // Preserve a quiet planner's ability to decline an oversized
            // or otherwise ineligible root without attempting hosted I/O.
            let walk = if pool.has_single_raw_checkpoint_inventory() {
                pool.prepare_published_member_node_walk(reference.object_key, reference.digest)?
                    .map(LocalFlushMapRead::Singleton)
            } else {
                pool.prepare_mirror_map_pair([Some((reference.object_key, reference.digest)), None])?
                    .filter(|walk| walk.supports_hosted_flush_map())
                    .map(LocalFlushMapRead::Mirror)
            };
            return Ok(Poll::Ready(walk.map(|walk| PinnedLocalFlushMap { plan, walk })));
        }
        let candidate = if pool.has_single_raw_checkpoint_inventory() {
            pool.prepare_volume_node_walk(reference.object_key, reference.digest, max_node_len)
                .map(|walk| walk.map(LocalFlushMapRead::Singleton))
        } else {
            pool.prepare_hosted_mirror_volume_map(reference.object_key, reference.digest, max_node_len)
                .map(|walk| walk.map(LocalFlushMapRead::Mirror))
        };
        match candidate {
            Ok(Some(walk)) => Ok(Poll::Ready(Some(PinnedLocalFlushMap { plan, walk }))),
            // A parked cut can rule out a candidate entirely. Until the
            // quiet planner can authenticate it, this is not a fallback or
            // a failure of a submitted READ: no descriptor has been lent.
            Ok(None) | Err(StoreError::InvalidOptions { .. }) => Ok(Poll::Pending),
            Err(error) => Err(error.into()),
        }
    }

    /// The exclusive export borrow fixes the admitted leaf bases and
    /// dirty data across both member turns. Only missing leaves need a
    /// map pin. A failed pin on a supported request is not a cache miss.
    fn prepare_hosted_map<'a>(&'a self, runtime: &PoolRuntime, host: &'a HostIo,
        start: u64, count: u64, deadline: Instant) -> Result<HostedReadPreflight<HostedVolumeMap<'a>>>
    {
        self.check_hosted_view(runtime)?;
        if Instant::now() >= deadline { return Err(timeout()); }
        let (offset, len) = self.read_bounds(start, count)?;
        let pool = runtime.pool();
        if len == 0 || len > VOLUME_CHUNK_SIZE
            || self.root.map_root.is_none() || self.root.geometry.map_level() > PreparedMemberNodeWalk::MAX_PATH_LEVEL
            || !pool.hosted_volume_read_layout_supported()
        { return Ok(HostedReadPreflight::Unsupported); }
        // An admitted cold reader cannot repair the selected controls.
        // Route only this pre-post condition to the guarded reader. A
        // parked selector, missing key or failed proof never takes it.
        if pool.hosted_selection_pending() {
            return Ok(if pool.host_selector_busy() { HostedReadPreflight::BusyUnposted }
                else { HostedReadPreflight::Unsupported });
        }
        let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
        let within = offset % VOLUME_CHUNK_SIZE;
        let chunks = [Some(chunk), (within + len > VOLUME_CHUNK_SIZE).then_some(chunk + 1)]
            .map(|id| id.filter(|key| !self.dirty_ranges.contains_key(key)));
        let mirror = !pool.has_single_raw_checkpoint_inventory();
        if chunks != [None, None] && (runtime.standalone_checkpoint_closed()
            || (pool.host_selector_busy() && !pool.hosted_volume_evidence_available()))
        { return Ok(HostedReadPreflight::BusyUnposted); }
        pool.require_host(host)?;
        let Some(debit) = host.reserve_read_scratch(volume_read_workspace(len)) else {
            if host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
            return Ok(HostedReadPreflight::BusyUnposted);
        };
        let read = if chunks == [None, None] { None } else {
            let root = self.root.map_root.ok_or_else(refused)?;
            let read = if mirror {
                pool.prepare_hosted_mirror_volume_map(root.object_key, root.digest, NODE_BOUNDS.branch)?
                    .map(PinnedVolumeLeafPaths::Mirror)
            } else {
                pool.prepare_volume_node_walk(root.object_key, root.digest, NODE_BOUNDS.branch)?
                    .map(PinnedVolumeLeafPaths::Singleton)
            };
            let Some(read) = read else { return Ok(HostedReadPreflight::BusyUnposted); };
            Some(read)
        };
        Ok(HostedReadPreflight::Ready(HostedVolumeMap {
            view: HostedVolumeView { volume: self, host, chunk, within, len, path: None, mirror, deadline,
                debit, selected: Cell::new(false) },
            chunks, read,
        }))
    }
}

#[must_use]
struct HostedVolumeMap<'a> {
    view: HostedVolumeView<'a>,
    chunks: [Option<u64>; 2],
    read: Option<PinnedVolumeLeafPaths>,
}

#[must_use]
struct HostedVolumeView<'a> {
    volume: &'a PoolVolume,
    host: &'a HostIo,
    chunk: u64,
    within: usize,
    len: usize,
    mirror: bool,
    path: Option<ResolvedVolumePath>,
    deadline: Instant,
    debit: ReadScratch,
    selected: Cell<bool>,
}

fn read_paths(
    walk: PreparedMemberNodeWalk, host: &HostIo, level: u8, chunks: [Option<u64>; 2], deadline: Instant,
) -> Result<ObservedTwoPaths<ObservedMemberNode>> {
    Ok(walk.read_hosted_volume_paths(host, level, NODE_BOUNDS, deadline, |bytes, level, active, _| {
        choose_volume_children(bytes, level, active, chunks)
    })?)
}

fn choose_volume_children(bytes: &[u8], level: u8, active: [bool; 2], chunks: [Option<u64>; 2])
    -> Option<[Option<(ObjectKey, [u8; 32])>; 2]>
{
    let mut children = [None; 2];
    for ((child, chunk), active) in children.iter_mut().zip(chunks).zip(active) {
        if let Some(chunk) = chunk.filter(|_| active) {
            *child = select_volume_map_child(bytes, level, volume_map_digit(chunk, level))
                .ok()?.map(|reference| (reference.object_key, reference.digest));
        }
    }
    Some(children)
}

impl<'a> HostedVolumeMap<'a> {
    pub fn read_hosted(self) -> Result<HostedVolumeView<'a>> {
        let Self { mut view, chunks, read } = self;
        let host = view.host;
        let Some(read) = read else { return Ok(view); };
        let level = view.volume.root.geometry.map_level();
        view.path = Some(match read {
            PinnedVolumeLeafPaths::Singleton(walk) => ResolvedVolumePath::Singleton(
                ResolvedVolumeLeaves::decode(read_paths(walk, host, level, chunks, view.deadline)?).ok_or_else(refused)?,
            ),
            PinnedVolumeLeafPaths::Mirror(walk) => {
                let observed = walk.read_hosted_volume_paths(host, level, NODE_BOUNDS, view.deadline, |bytes, level, active, _| {
                    choose_volume_children(bytes, level, active, chunks)
                })?;
                ResolvedVolumePath::Mirror(Box::new(ResolvedVolumeLeaves::decode(observed).ok_or_else(refused)?))
            }
        });
        Ok(view)
    }
}

impl<'a> HostedVolumeView<'a> {
    fn deliver(self, bytes: Vec<u8>) -> HostedVolumeData {
        HostedVolumeData(Delivery::Member { bytes, _space: self.debit })
    }

    fn leaves(&self) -> [volume_ranges::LeafView<'_>; 2] {
        let base = match &self.path {
            Some(ResolvedVolumePath::Singleton(path)) => volume_leaf_spans(path),
            Some(ResolvedVolumePath::Mirror(path)) => volume_leaf_spans(path),
            None => [None, None],
        };
        std::array::from_fn(|i| volume_ranges::LeafView::new(base[i].unwrap_or(&[]),
            self.volume.dirty_ranges.get(&(self.chunk + i as u64))))
    }

    fn supply(&self, bytes: &mut [u8]) {
        self.volume.supply_volume_edits(self.chunk, self.within, bytes);
    }

    /// Never resolve an overwritten, discarded or hole block by fetching
    /// the old payload. The remaining slices keep their exact source
    /// offset, allocation length, placement and digest.
    fn prepare_hosted_payload(&self, runtime: &PoolRuntime) -> Result<HostedReadPreflight<HostedVolumeSelection<'_>>> {
        // A pre-effect Busy can be rechecked, but only one result may
        // consume this map's prepaid envelope.
        if self.selected.get() { return Err(refused()); }
        self.volume.check_hosted_view(runtime)?;
        let pool = runtime.pool();
        pool.require_host(self.host)?;
        if self.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if Instant::now() >= self.deadline { return Err(timeout()); }
        if self.path.is_some() && pool.host_selector_busy() && !pool.hosted_volume_evidence_available() {
            return Ok(HostedReadPreflight::BusyUnposted);
        }
        match self.check_hosted_map_births(runtime)? {
            Poll::Ready(true) => (),
            Poll::Pending => return Ok(HostedReadPreflight::BusyUnposted),
            Poll::Ready(false) => return Ok(HostedReadPreflight::StaleView),
        }
        let payload_plan = {
            let mut spans = volume_ranges::clean_read_spans(self.leaves(), self.within, self.len).peekable();
            if spans.peek().is_none() {
                // A request with neither a map nor a payload dependency
                // belongs to private_export, never to this completion.
                if self.path.is_none() { return Err(refused()); }
                self.selected.set(true);
                // The selected map is the READ for this request. Supply
                // edits and holes outside the owner, without a second post.
                return Ok(HostedReadPreflight::Ready(HostedVolumeSelection::Covered));
            }
            // Decide representation before the first payload post. The
            // checked guarded plan, never a worker error, owns compatibility.
            let mut compatibility = false;
            let rows = spans.inspect(|(span, _)| {
                compatibility |= volume_span_read_binding(span).is_none();
            });
            let plan = PoolVolume::scatter_volume_spans(self.within..self.within + self.len, rows, VolumeScatter::Hosted);
            if compatibility { None } else { Some(plan.ok_or_else(refused)?) }
        };
        if runtime.standalone_checkpoint_closed() || (pool.host_selector_busy() && !pool.hosted_volume_evidence_available()) {
            return Ok(HostedReadPreflight::BusyUnposted);
        }
        let Some((bindings, output)) = payload_plan else {
            if runtime.volume_turn_held() { return Ok(HostedReadPreflight::BusyUnposted); }
            self.selected.set(true);
            let bytes = self.read_guarded_payload(pool)?;
            return Ok(HostedReadPreflight::Ready(HostedVolumeSelection::Complete(bytes)));
        };
        let reads = pool.bind_hosted_volume_payloads(self.mirror, &bindings)?;
        let Some(reads) = reads else { return Ok(HostedReadPreflight::BusyUnposted); };
        self.selected.set(true);
        Ok(HostedReadPreflight::Ready(HostedVolumeSelection::Detached(HostedVolumePayload { map: self, reads, output })))
    }

    /// The observed map already proved this input is a representation the
    /// raw hosted payload path cannot carry. Keep that map; do not walk it
    /// again or use this path to handle a failed payload transfer.
    fn read_guarded_payload(&self, pool: &Pool) -> Result<Vec<u8>> {
        let [left, right] = self.leaves();
        let mut bytes = vec![0; self.len];
        let prefix = self.len.min(VOLUME_CHUNK_SIZE - self.within);
        let (head, tail) = bytes.split_at_mut(prefix);
        let load = |span| {
            if Instant::now() >= self.deadline { return Err(timeout()); }
            load_volume_span(pool, span)
        };
        copy_selected_spans(left.clean(self.within, prefix), self.within, head, load)?;
        copy_selected_spans(right.clean(0, self.len - prefix), 0, tail, load)?;
        self.supply(&mut bytes);
        Ok(bytes)
    }

    fn check_hosted_map_births(&self, runtime: &PoolRuntime) -> Result<Poll<bool>> {
        let pool = runtime.pool();
        match &self.path {
            Some(ResolvedVolumePath::Singleton(path)) if !self.mirror => path.join_hosted_births(|node| node.hosted_birth_state(pool)),
            Some(ResolvedVolumePath::Mirror(path)) if self.mirror => path.join_hosted_births(|node| node.hosted_birth_state(pool)),
            None => Ok(Poll::Ready(self.volume.dirty_ranges.contains_key(&self.chunk)
                && (self.within + self.len <= VOLUME_CHUNK_SIZE || self.volume.dirty_ranges.contains_key(&(self.chunk + 1))))),
            _ => Err(refused()),
        }
    }

}

impl<N> ResolvedVolumeLeaves<N> {
    fn join_hosted_births(&self, mut sample: impl FnMut(&N) -> tidefs_local_object_store::Result<Poll<bool>>)
        -> Result<Poll<bool>>
    {
        rejoin_volume_witnesses(std::iter::once(&self.map).chain(self.interior.iter().flatten())
            .chain(self.leaves.iter().flatten().map(|(node, _)| node)).map(|node| sample(node).map_err(Into::into)))
    }
}

// Pending evidence never hides a definitive change or integrity error.
fn rejoin_volume_witnesses(samples: impl Iterator<Item = Result<Poll<bool>>>) -> Result<Poll<bool>> {
    let mut pending = false;
    let mut changed = false;
    for sample in samples {
        match sample? {
            Poll::Ready(true) => (),
            Poll::Pending => pending = true,
            Poll::Ready(false) => changed = true,
        }
    }
    Ok(if changed { Poll::Ready(false) } else if pending { Poll::Pending } else { Poll::Ready(true) })
}

fn volume_leaf_spans<N>(path: &ResolvedVolumeLeaves<N>) -> [Option<&[volume_ranges::Span]>; 2] {
    path.leaves.each_ref().map(|leaf| leaf.as_ref().map(|(_, spans)| spans.as_slice()))
}

#[must_use]
enum HostedVolumeSelection<'a> {
    Covered,
    Complete(Vec<u8>),
    Detached(HostedVolumePayload<'a>),
}

#[must_use]
struct HostedVolumePayload<'a> {
    map: &'a HostedVolumeView<'a>,
    reads: HostedVolumeReads,
    output: VolumeReadOutput,
}

#[must_use]
struct HostedVolumeReply<'a> {
    map: &'a HostedVolumeView<'a>,
    births: Vec<(RawProtectionIdentity, [Option<[u8; 32]>; 2])>,
    bytes: Vec<u8>,
}

impl<'a> HostedVolumePayload<'a> {
    pub fn read(self) -> Result<HostedVolumeReply<'a>> {
        let host = self.map.host;
        let VolumeReadOutput::Scatter { len, slices } = self.output else { return Err(refused()); };
        let mut assembly = super::VolumeAssembly::new(len, slices);
        let births = self.reads.read(host, self.map.deadline, |index, bytes| assembly.accept(index, bytes))?;
        let mut bytes = assembly.finish()?;
        self.map.supply(&mut bytes);
        Ok(HostedVolumeReply { map: self.map, births, bytes })
    }
}

impl HostedVolumeReply<'_> {
    fn finish(&mut self, runtime: &PoolRuntime) -> Result<HostedReadPreflight<Vec<u8>>> {
        self.map.volume.check_hosted_view(runtime)?;
        if Instant::now() >= self.map.deadline { return Err(timeout()); }
        if self.bytes.len() != self.map.len { return Err(refused()); }
        let pool = runtime.pool();
        pool.require_host(self.map.host)?;
        if self.map.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        let witnesses = std::iter::once_with(|| self.map.check_hosted_map_births(runtime))
            .chain(self.births.iter().map(|(birth, checksum)| pool.hosted_volume_birth_state(birth, checksum).map_err(Into::into)));
        let current = rejoin_volume_witnesses(witnesses)?;
        if self.map.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        Ok(deliver_volume_reply(current, &mut self.bytes))
    }
}

fn deliver_volume_reply(state: Poll<bool>, bytes: &mut Vec<u8>) -> HostedReadPreflight<Vec<u8>> {
    match state {
        Poll::Pending => HostedReadPreflight::BusyUnposted,
        Poll::Ready(false) => HostedReadPreflight::StaleView,
        Poll::Ready(true) => HostedReadPreflight::Ready(std::mem::take(bytes)),
    }
}

/// The transport supplies access to its *existing* owner, not a second
/// scheduler or a choice of reader. Never retain a guard across a wait.
pub trait VolumeReadOwner {
    fn standalone(&self) -> bool;
    fn try_read_owner<T>(&self, read: impl FnOnce(&PoolRuntime) -> Result<T>) -> Result<Option<T>>;
}

/// A hosted payload has no conversion to an uncharged transport buffer.
pub struct HostedVolumeData(Delivery);

enum Delivery {
    Empty,
    Resident(ProjectedRead),
    Member { bytes: Vec<u8>, _space: ReadScratch },
}

impl HostedVolumeData {
    pub fn bytes(&self) -> &[u8] {
        match &self.0 {
            Delivery::Empty => &[],
            Delivery::Resident(image) => image.bytes(),
            Delivery::Member { bytes, .. } => bytes,
        }
    }
}

fn projection_error(source: std::io::Error) -> PoolRuntimeError {
    PoolRuntimeError::Store(StoreError::Io {
        operation: "hosted volume projection", path: PathBuf::new(), source,
    })
}

/// One deadline, one registration, one exclusively borrowed export. A
/// stale observation restarts selection; a busy rejoin keeps its result.
struct ReadRequest<'a, O> {
    host: &'a HostIo,
    owner: &'a O,
    volume: &'a PoolVolume,
    start: u64,
    count: u64,
    deadline: Instant,
}

impl PoolVolume {
    pub fn read_hosted_export(&self, owner: &impl VolumeReadOwner, host: &HostIo,
        start: u64, count: u64, deadline: Instant) -> Result<HostedVolumeData>
    {
        let request = ReadRequest { host, owner, volume: self, start, count, deadline };
        let (offset, len) = self.read_bounds(start, count)?;
        request.live()?;
        let result = if let Some(edits) = self.private_export(offset, len, VOLUME_CHUNK_SIZE) {
            // No competing writer can mutate this export while borrowed.
            // Capture directly in the sealed reply; never fetch the base.
            HostedVolumeData(Delivery::Resident(host.read_pieces_until(len, deadline, edits.pieces())
                .map_err(projection_error)?))
        } else {
            request.resolve(len)?
        };
        request.live()?;
        if result.bytes().len() != len { return Err(refused()); }
        Ok(result)
    }
}

impl<O: VolumeReadOwner> ReadRequest<'_, O> {
    fn live(&self) -> Result<()> {
        if self.host.lost() { return Err(PoolRuntimeError::PublicationRequiresReopen); }
        if Instant::now() >= self.deadline { return Err(timeout()); }
        Ok(())
    }

    fn wait(&self) -> Result<()> {
        self.host.wait_event(None, self.deadline).map_err(projection_error)
    }

    fn under_owner<T>(&self, mut read: impl FnMut(&PoolRuntime) -> Result<T>) -> Result<T> {
        loop {
            self.live()?;
            if let Some(value) = self.owner.try_read_owner(|runtime| {
                self.live()?;
                read(runtime)
            })? { return Ok(value); }
            self.wait()?;
        }
    }

    fn guarded(&self, len: usize) -> Result<HostedVolumeData> {
        let space = loop {
            self.live()?;
            if len == 0 { break None; }
            if let Some(space) = self.host.reserve_read_scratch(len as u64) { break Some(space); }
            self.wait()?;
        };
        loop {
            let read = self.under_owner(|runtime| {
                self.volume.check_hosted_view(runtime)?;
                runtime.pool().require_host(self.host)?;
                if runtime.standalone_checkpoint_closed() || runtime.volume_turn_held() { return Ok(None); }
                self.volume.read_blocks(runtime, self.start, self.count).map(Some)
            })?;
            if let Some(bytes) = read {
                return Ok(HostedVolumeData(match space {
                    Some(space) => Delivery::Member { bytes, _space: space },
                    None if bytes.is_empty() => Delivery::Empty,
                    None => return Err(refused()),
                }));
            }
            self.wait()?;
        }
    }

    fn resolve(&self, len: usize) -> Result<HostedVolumeData> {
        use HostedReadPreflight::*;
        'request: loop {
            let (map, signal) = self.under_owner(|runtime| {
                let map = self.volume.prepare_hosted_map(runtime, self.host, self.start, self.count, self.deadline)?;
                let signal = self.owner.standalone().then(|| runtime.standalone_checkpoint_admission());
                Ok((map, signal))
            })?;
            let map = match map {
                Ready(map) => map,
                BusyUnposted | StaleView => { self.wait()?; continue; }
                Unsupported => return self.guarded(len),
            };
            let released = || { if let Some(admission) = &signal { admission.read_stage_finished(); } };
            let observed = map.read_hosted();
            released();
            let map = observed?;
            let payload = loop {
                match self.under_owner(|runtime| map.prepare_hosted_payload(runtime))? {
                    Ready(HostedVolumeSelection::Covered) => {
                        let edits = self.volume.export_edits(map.chunk, map.within, map.len);
                        return Ok(map.deliver(edits.assemble()));
                    }
                    Ready(HostedVolumeSelection::Complete(bytes)) => return Ok(map.deliver(bytes)),
                    Ready(HostedVolumeSelection::Detached(body)) => break body,
                    BusyUnposted => self.wait()?,
                    StaleView => { self.wait()?; continue 'request; }
                    Unsupported => return Err(refused()),
                }
            };
            let result = payload.read();
            released();
            let mut reply = result?;
            loop {
                match self.under_owner(|runtime| reply.finish(runtime))? {
                    Ready(bytes) => return Ok(map.deliver(bytes)),
                    BusyUnposted => self.wait()?,
                    StaleView => { self.wait()?; continue 'request; }
                    Unsupported => return Err(refused()),
                }
            }
        }
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn hosted_export_reads_one_mib_across_two_fragmented_leaves() {
        use volume_ranges::{BLOCK, BLOCKS};

        for copies in [1, 2] {
            let dir = tempfile::tempdir().unwrap();
            let members = (0..copies).map(|i| {
                let path = dir.path().join(format!("member-{i}.img"));
                std::fs::File::create(&path).unwrap().set_len(128 << 20).unwrap();
                path
            }).collect::<Vec<_>>();
            let mut runtime = PoolRuntime::open_block_devices(
                dir.path(), &members, "tank", PoolRedundancyPolicy::Replicated { copies }, &StoreOptions::default(),
            ).unwrap();
            crate::tests::create_volume(&mut runtime, "fragmented", 83);
            let mut volume = runtime.open_volume_export("fragmented").unwrap();
            let start = u64::from(BLOCKS) / 2;
            let mut expected = vec![0; 1 << 20];
            for leaf in 0..2 {
                for wave in 0..10 {
                    // Flush each wave so even a pack of short nonadjacent
                    // runs cannot reduce this to sixteen physical rows.
                    for part in 0..5 {
                        let block = leaf * (usize::from(BLOCKS) / 2) + wave * 12 + part * 2;
                        let value = (1 + leaf * 50 + wave * 5 + part) as u8;
                        let payload = [value; BLOCK];
                        volume.write_blocks(&runtime, start + block as u64, &payload).unwrap();
                        expected[block * BLOCK..(block + 1) * BLOCK].copy_from_slice(&payload);
                    }
                    volume.flush(&mut runtime).unwrap();
                }
            }
            if copies == 1 {
                // The exact same clean view is readable through the
                // charged hosted envelope but too fragmented for the
                // older immutable scatter plan.
                let mapped = volume.prepare_volume_map_read(&runtime, start, (expected.len() / BLOCK) as u64, true)
                    .unwrap().expect("legacy map observation").read().expect("legacy map read");
                assert!(mapped.finish(&runtime, true).unwrap().is_none());
            }
            let fence = std::fs::File::create(dir.path().join("claim")).unwrap();
            runtime.pool().admit_fixture_host(fence).unwrap();
            let host = runtime.pool().join_host_io(Some(1)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            let HostedReadPreflight::Ready(map) = volume.prepare_hosted_map(
                &runtime, &host, start, (expected.len() / BLOCK) as u64, deadline,
            ).unwrap() else { panic!("the full export request must take the hosted route"); };
            let view = map.read_hosted().unwrap();
            assert!(view.leaves().iter().all(|leaf| leaf.clean(0, VOLUME_CHUNK_SIZE).count() > 16));
            let before = host.read_terminals().0;
            let HostedReadPreflight::Ready(HostedVolumeSelection::Detached(payload)) =
                view.prepare_hosted_payload(&runtime).unwrap()
            else { panic!("the full two-leaf request must not fall back"); };
            let mut reply = payload.read().unwrap();
            assert!(reply.births.len() > 16, "expect multiple physical groups, not just slices of a few allocations");
            let after = host.read_terminals().0;
            assert_eq!(after - before, reply.births.len() as u64 * u64::from(copies));

            // A bad witness on the last allocation must suppress the entire
            // reply; retrying the join must not send another member read.
            let last = reply.births.len() - 1;
            let checksum = std::mem::replace(&mut reply.births[last].1[0], Some([0xff; 32]));
            assert!(reply.finish(&runtime).is_err());
            assert_eq!(reply.bytes.len(), expected.len());
            reply.births[last].1[0] = checksum;
            let HostedReadPreflight::Ready(bytes) = reply.finish(&runtime).unwrap()
            else { panic!("all verified allocations should join under the original export"); };
            assert_eq!(bytes, expected);
            assert_eq!(host.read_terminals().0, after);
        }
    }

    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn hosted_volume_admission_and_delivery_share_the_import_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut runtime, "funded-read", 85);
        assert!(runtime.warm_host_body().unwrap());
        let fence = std::fs::File::create(dir.path().join("claim")).unwrap();
        runtime.pool().admit_fixture_host(fence).unwrap();
        let host = runtime.pool().join_host_io(Some(1)).unwrap();
        let mut volume = runtime.open_volume_export("funded-read").unwrap();
        let data = [0x73; volume_ranges::BLOCK];
        volume.write_blocks(&runtime, 0, &data).unwrap();
        // A complete private interval must work even when no new owner
        // turn can be acquired. It still needs a real READ and its debit.
        struct Unavailable;
        impl VolumeReadOwner for Unavailable {
            fn standalone(&self) -> bool { false }
            fn try_read_owner<T>(&self, _: impl FnOnce(&PoolRuntime) -> Result<T>) -> Result<Option<T>> {
                panic!("a private read tried to borrow the Pool owner")
            }
        }
        let blocks = u64::from(volume_ranges::BLOCKS);
        volume.write_blocks(&runtime, blocks, &data).unwrap();
        let read = |deadline| volume.read_hosted_export(&Unavailable, &host, 1, blocks, deadline);
        let before = host.read_terminals();
        let credit = host.reserve_read_result().unwrap();
        let slot = host.reserve_read_result().unwrap();
        assert!(read(Instant::now() + Duration::from_millis(10)).is_err());
        assert_eq!(host.read_terminals(), before);
        drop(slot);
        let private = read(Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!(private.bytes().len(), VOLUME_CHUNK_SIZE);
        let (holes, last) = private.bytes().split_at(VOLUME_CHUNK_SIZE - data.len());
        assert!(holes.iter().all(|byte| *byte == 0));
        assert_eq!(last, &data);
        assert_eq!(host.read_terminals(), (before.0, before.1 + 1));
        assert!(host.reserve_read_result().is_none());
        assert!(host.reserve_read_scratch((20 << 20) - (VOLUME_CHUNK_SIZE as u64 / 2) + 1).is_none());
        drop((private, credit));
        assert!(host.reserve_read_scratch(20 << 20).is_some());
        volume.flush(&mut runtime).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // Fill the shared ledger. This must refuse even a map pin, not
        // merely make a provider READ wait after media work was issued.
        let total = 20 << 20; // one registered READ port
        let pressure = host.reserve_read_scratch(total).unwrap();
        let prepare = || volume.prepare_hosted_map(&runtime, &host, 0, 1, deadline).unwrap();
        assert!(matches!(prepare(), HostedReadPreflight::BusyUnposted));
        drop(pressure);
        let pressure = host.reserve_read_scratch(total - volume_read_workspace(data.len())).unwrap();
        let HostedReadPreflight::Ready(map) = prepare() else { panic!("one read fits"); };
        assert!(matches!(prepare(), HostedReadPreflight::BusyUnposted));
        let map = map.read_hosted().unwrap();
        let HostedReadPreflight::Ready(HostedVolumeSelection::Detached(body)) = map.prepare_hosted_payload(&runtime).unwrap()
            else { panic!("committed allocation needs a hosted payload read"); };
        assert!(map.prepare_hosted_payload(&runtime).is_err(), "one reservation cannot fund two replies");
        let mut reply = body.read().unwrap();
        assert!(matches!(prepare(), HostedReadPreflight::BusyUnposted));
        let HostedReadPreflight::Ready(bytes) = reply.finish(&runtime).unwrap() else { panic!("current result"); };
        assert_eq!(bytes, data);
        drop(reply);
        let delivery = map.deliver(bytes);
        assert_eq!(delivery.bytes(), &data);
        assert!(matches!(prepare(), HostedReadPreflight::BusyUnposted));
        drop(delivery);
        assert!(matches!(prepare(), HostedReadPreflight::Ready(_)));
        drop(pressure);
    }

    #[test]
    fn final_owner_contention_retries_the_same_reply_in_either_evidence_order() {
        for samples in [[Poll::Pending, Poll::Ready(true)], [Poll::Ready(true), Poll::Pending]] {
            let mut assembled = vec![0x6b; 4096];
            let pointer = assembled.as_ptr();
            let state = rejoin_volume_witnesses(samples.into_iter().map(Ok)).unwrap();
            assert!(matches!(deliver_volume_reply(state, &mut assembled), HostedReadPreflight::BusyUnposted));
            assert_eq!(assembled.as_ptr(), pointer);
            let state = rejoin_volume_witnesses([Ok(Poll::Ready(true)), Ok(Poll::Ready(true))].into_iter()).unwrap();
            let HostedReadPreflight::Ready(delivery) = deliver_volume_reply(state, &mut assembled)
                else { panic!("the paid reply is current again"); };
            assert_eq!(delivery.as_ptr(), pointer);
            assert_eq!(delivery, vec![0x6b; 4096]);
        }
    }

    #[test]
    fn pending_does_not_hide_changed_birth_or_integrity_failure() {
        let state = rejoin_volume_witnesses([Ok(Poll::Pending), Ok(Poll::Ready(false))].into_iter()).unwrap();
        assert_eq!(state, Poll::Ready(false));
        assert!(rejoin_volume_witnesses([Ok(Poll::Ready(false)), Ok(Poll::Pending), Err(refused())].into_iter()).is_err());
    }
}

impl PreparedLocalVolumeFlush<'_> {
    pub fn needs_flush_map(&self) -> bool {
        matches!(self.prepared.successor, PreparedVolumeSuccessor::Leaves(_))
    }

    pub(super) fn check_detached_flush_map(&self, runtime: &PoolRuntime) -> Result<()> {
        if self.map_predecessor.as_ref().is_some_and(|prior| !prior.is_current(self.volume, runtime)) {
            return Err(PoolRuntimeError::volume_selector_busy());
        }
        Ok(())
    }
}

impl PinnedLocalFlushMap {
    pub fn read_hosted_until(self, host: &HostIo, deadline: Instant) -> Result<ReadLocalFlushMap> {
        let Self { plan, walk } = self;
        let (level, budget) = (plan.level, plan.budget);
        let mut failure = None;
        plan.finish(|select| {
            let result = match walk {
                LocalFlushMapRead::Singleton(walk) => walk.read_hosted_flush_map_until(host, level, budget, deadline, select)
                    .map(|(node, children)| FlushMapEvidence::Singleton { node, children }),
                LocalFlushMapRead::Mirror(walk) => walk.read_hosted_flush_map_until(host, level, budget, deadline, select)
                    .map(|(node, children)| FlushMapEvidence::Mirror(Box::new(MirrorFlushMapEvidence { node, children }))),
            };
            match result {
                Ok(evidence) => Some(evidence),
                Err(error) => { failure = Some(error); None }
            }
        }).ok_or_else(|| failure.map_or_else(|| PoolRuntimeError::InvalidVolume("hosted flush map unavailable"), PoolRuntimeError::from))
    }
}

impl<'volume, 'data> PinnedLocalVolumeLeaves<'volume, 'data> {
    pub fn read_hosted_until(self, host: &HostIo, deadline: Instant) -> Result<VerifiedLocalVolumeLeaves<'volume, 'data>> {
        let Self { write, ranges, read } = self;
        let PinnedVolumeLeafPaths::Singleton(walk) = read else { return Err(refused()); };
        let chunks = ranges.each_ref().map(|range| range.as_ref().map(|range| range.index));
        let path = read_paths(walk, host, write.volume.root.geometry.map_level(), chunks, deadline)?;
        if Instant::now() >= deadline { return Err(timeout()); }
        let verified = decode_volume_edit_path(path, ranges, &write.operation).ok_or_else(refused)?;
        Ok(VerifiedLocalVolumeLeaves { write, verified: Some(VerifiedVolumeEdit::Singleton(verified)) })
    }
}

impl<'volume, 'data> VerifiedLocalVolumeLeaves<'volume, 'data> {
    pub fn finish_hosted(self, runtime: &PoolRuntime) -> Result<PlannedLocalVolumeEdit<'volume, 'data>> {
        let Self { mut write, verified } = self;
        write.volume.check_flush_predecessor(runtime, false)?;
        let Some(VerifiedVolumeEdit::Singleton(path)) = verified else { return Err(refused()); };
        let leaves = path.live_leaves(|node| node.is_current(runtime.pool())).ok_or_else(refused)?;
        let planned = write.planned.get_or_insert_with(Vec::new);
        planned.extend(leaves.into_iter().flatten().map(|leaf| leaf.entry));
        planned.sort_unstable_by_key(|entry| entry.0);
        Ok(write)
    }
}

impl PinnedLocalFlushMap {
    pub fn read_hosted(self, host: &HostIo) -> Result<ReadLocalFlushMap> {
        let Self { plan, walk } = self;
        let LocalFlushMapRead::Singleton(walk) = walk else { return Err(refused()); };
        let (level, budget) = (plan.level, plan.budget);
        let mut failure = None;
        let map = plan.finish(|select| {
            match walk.read_hosted_flush_map(host, level, budget, select) {
                Ok((node, children)) => Some(FlushMapEvidence::Singleton { node, children }),
                Err(error) => { failure = Some(error); None }
            }
        });
        map.ok_or_else(|| failure.map_or_else(refused, PoolRuntimeError::from))
    }
}
