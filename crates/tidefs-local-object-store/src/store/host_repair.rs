// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One public raw replacement PUT, split only at the physical body write.
use super::*;
use crate::host_io::{Completion, HostIo, Image, Lane, Offer, MAX_IMAGE};
use rustix::event::{poll, PollFd, PollFlags, Timespec};

const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

struct WriteFailure {
    error: StoreError,
    unsent: bool,
}

#[must_use = "join the original repair body or fence the raw import"]
pub(crate) struct ReservedRepairBody {
    owner: Arc<RawMutationGate>,
    host: HostIo,
    file: File,
    path: PathBuf,
    offered: Option<(Offer, Image)>,
    outcome: Option<std::result::Result<Image, WriteFailure>>,
    location: ObjectLocation,
    end: u64,
    next: u64,
    digest: ProductionIntegrityDigest,
    predecessor: ObjectLocation,
    span: raw_span::Active,
    receipt: raw_receipt_selection::Selection,
    generation: u64,
    joined: bool,
}

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "raw repair body lost its exact append or terminal" }
}

pub(crate) fn repair_body_is_backpressure(error: &StoreError) -> bool {
    matches!(error, StoreError::Io {
        operation: "reserve busy raw repair body lane" | "post unsent raw repair body", source, ..
    } if source.kind() == io::ErrorKind::WouldBlock)
}

impl ReservedRepairBody {
    pub(crate) fn run(&mut self) {
        let Some((offer, image)) = self.offered.take() else {
            self.owner.fence_transition();
            return;
        };
        self.outcome = Some(self.install(offer, image));
    }

    fn install(&self, offer: Offer, image: Image) -> std::result::Result<Image, WriteFailure> {
        let uncertain = |error| WriteFailure { error, unsent: false };
        if self.host.lost() || !self.host.transactions().checkpoint_active() || self.host.transactions().installing()
            || !self.owner.owns(PhysicalDuty::Repair)
        { return Err(uncertain(invalid())); }
        let mut pending = offer.install(&self.file, self.location.record_offset, image).map_err(|error| {
            // SOCK_SEQPACKET EAGAIN from the submit itself is the only
            // certified no-send outcome. A reply with that errno is not.
            let unsent = error.kind() == io::ErrorKind::WouldBlock && !self.host.lost();
            let operation = if unsent { "post unsent raw repair body" } else { "post raw repair body" };
            WriteFailure { unsent, error: io_error(operation, &self.path, error) }
        })?;
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            match pending.poll() {
                Ok(Some(Completion::Done)) if !self.host.lost() => {
                    return pending.take_install_witness().ok_or_else(|| uncertain(invalid()));
                }
                Ok(Some(_)) => return Err(uncertain(invalid())),
                Ok(None) => (),
                Err(error) => return Err(uncertain(io_error("collect raw repair body", &self.path, error))),
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(uncertain(io_error("wait for raw repair body", &self.path, io::ErrorKind::TimedOut.into())));
            }
            let timeout = Timespec { tv_sec: remaining.as_secs() as _, tv_nsec: remaining.subsec_nanos() as _ };
            let fd = pending.readiness();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => (),
                Err(error) => return Err(uncertain(io_error("poll raw repair body", &self.path, error.into()))),
            }
        }
    }

    fn release(&mut self) {
        self.joined = true;
        self.owner.release(PhysicalDuty::Repair);
    }
}

impl Drop for ReservedRepairBody {
    fn drop(&mut self) {
        if !self.joined { self.owner.fence_transition(); }
    }
}

impl LocalObjectStore {
    pub(crate) fn reserve_repair_body(
        &mut self, host: &HostIo, target: ReceiptBoundPhysicalLifetime,
        pending: DeadObjectEntry, payload: &[u8],
    ) -> Result<Option<ReservedRepairBody>> {
        let key = target.logical_object_key;
        self.pool_raw_mutation_allowed.as_ref().ok_or_else(invalid)?.require_host(host)?;
        self.ensure_writable("reserve raw repair body")?;
        self.ensure_pool_raw_mutation_allowed()?;
        Self::ensure_public_pool_key_mutation_allowed(key)?;
        if host.lost() || !host.transactions().checkpoint_active() || host.transactions().installing() { return Err(invalid()); }
        // Unlike a new body, this replacement must have a durable death
        // for its current physical birth. A changed row or target loses
        // the repair; it must not authorize even an ordinary locked put.
        if pending.object_id != target.reclaim_object_id || pending.replacement_receipt.is_some()
            || !pending.eligible || pending.enqueued_at_txg >= pending.death_commit_group
            || self.receipt_bound_dead_object_entry_pool_internal(&pending.object_id) != Some(pending)
            || self.current_receipt_bound_physical_lifetime_pool_internal(key)? != target
        { return Err(invalid()); }
        let predecessor = target.location;
        if key == crate::pool::Pool::canonical_root_key() || is_public_scan_internal_key(key)
            || is_strict_pool_authority_key(key) || !self.raw_checkpoint_authority_ready()
            || !self.requires_append_only_raw_member() || self.compression_config.is_some()
            || self.fault_injection_config.is_some() || self.options.replica_count() != 0
            || !self.replicas.is_empty() || self.raw_named_birth_held_except(key, Some(predecessor))
            || self.hosted_prefix_hold.is_some() || self.hosted_checkpoint_hold.is_some()
            || self.prepared_receipt_activation.is_some() || self.funded_prefix_end.is_some()
        { return Ok(None); }
        let Some(span) = self.raw_span.filter(|span| span.held_workspace().is_none()) else { return Ok(None); };
        let Some(receipt) = self.raw_receipt_selection else { return Ok(None); };
        let Some(owner) = self.pool_raw_mutation_allowed.clone() else { return Ok(None); };
        let start = self.current_offset;
        let record_bytes = Self::checked_record_total_len_u64(payload.len() as u64);
        let Some(end) = start.checked_add(record_bytes) else { return Ok(None); };
        let Some(extent) = end.checked_add(RECORD_HEADER_LEN_U64) else { return Ok(None); };
        if extent > self.block_device_usable_end()? || record_bytes + RECORD_HEADER_LEN_U64 > MAX_IMAGE as u64
            || self.raw_bodies.ranges().any(|held| held.start < extent && start < held.end)
        { return Ok(None); }
        let flags = rustix::fs::fcntl_getfl(&self.current_file)
            .map_err(|error| io_error("inspect raw repair member", &self.root, error.into()))?;
        if flags.intersects(rustix::fs::OFlags::APPEND | rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECT) {
            return Ok(None);
        }
        // Observe the actual ordinary replay stop before reserving any
        // write. A complete raw prefix cannot be guessed from memory.
        let mut stop = [0; RECORD_HEADER_LEN];
        RawPositionedIo::SingleAttempt.read_at(&self.current_file, &mut stop, start)
            .map_err(|error| io_error("observe raw repair append stop", &self.root, error))?;
        if stop != [0; RECORD_HEADER_LEN] {
            self.fence_raw_checkpoint_predecessor();
            return Err(StoreError::InvalidOptions { reason: RAW_TAIL_TERMINATOR_CHANGED });
        }
        if let Err(error) = span.verify_settled_selectors(&self.current_file, &self.root)
            .and_then(|_| receipt.verify_checkpoint_predecessor(&self.current_file, &self.root))
        {
            if !matches!(error, StoreError::Io { .. }) { self.fence_raw_checkpoint_predecessor(); }
            return Err(error);
        }
        let offer = host.reserve(Lane::Scrub)
            .map_err(|error| io_error("reserve raw repair body lane", &self.root, error))?
            .ok_or_else(|| io_error("reserve busy raw repair body lane", &self.root, io::ErrorKind::WouldBlock.into()))?;
        let payload_len = self.admit_store_put(payload, true)?;
        let checksum = crate::primitives::checksum(&self.options.worker_budget, payload.len(), || checksum64(payload));
        let sequence = self.next_sequence;
        let next = sequence.checked_add(1).ok_or(StoreError::InvalidOptions {
            reason: "object-store physical lifetime sequence exhausted",
        })?;
        let record = self.append_record_header(RecordKind::Put, key, payload_len, checksum, sequence, 0, AppendMode::Ordinary);
        let range = checked_record_range(record, self.current_segment_id, start)?;
        if range.end_offset != end { return Err(invalid()); }
        let location = ObjectLocation { key, segment_id: self.current_segment_id, record_offset: start,
            payload_offset: range.payload_offset, payload_len, sequence, payload_checksum: checksum };
        let lifetime = ReceiptBoundPhysicalLifetime::from_location(key, location);
        if self.receipt_bound_physical_lifetimes.contains_key(&lifetime.reclaim_object_id) {
            return Err(StoreError::InvalidDeadObjectReceipt { reason: "receipt-bound physical lifetime identity collision" });
        }
        let frame = encode_record_frame(record, payload);
        let [header, body, footer, trailer] = frame.slices();
        let image = Image::from_slices(&[header, body, footer, trailer, std::io::IoSlice::new(&stop)])
            .map_err(|error| io_error("seal raw repair body image", &self.root, error))?;
        let file = self.current_file.try_clone().map_err(|error| io_error("retain raw repair member", &self.root, error))?;
        if !owner.acquire(PhysicalDuty::Repair) {
            return Err(io_error("reserve busy raw repair body lane", &self.root, io::ErrorKind::WouldBlock.into()));
        }
        let generation = self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK;
        Ok(Some(ReservedRepairBody { owner, host: host.clone(), file, path: self.root.clone(),
            offered: Some((offer, image)), outcome: None, location, end, next, digest: frame.digest,
            predecessor, span, receipt, generation, joined: false }))
    }

    pub(crate) fn join_repair_body(&mut self, mut work: ReservedRepairBody, payload: &[u8]) -> Result<StoredObject> {
        if !self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &work.owner))
            || !work.owner.owns(PhysicalDuty::Repair)
            || work.host.lost() || !work.host.transactions().checkpoint_active() || work.host.transactions().installing()
            || self.current_offset != work.location.record_offset || self.next_sequence != work.location.sequence
            || self.current_segment_id != work.location.segment_id
            || self.index_location(&work.location.key) != Some(work.predecessor)
            || self.raw_span.is_none_or(|span| span.selector() != work.span.selector() || span.identity() != work.span.identity())
            || self.raw_receipt_selection != Some(work.receipt)
            || self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK != work.generation
        { return Err(invalid()); }
        let result = (|| {
            match work.outcome.take().ok_or_else(invalid)? {
                Err(failure) if failure.unsent => {
                    self.verify_block_device_tail_terminator(work.location.record_offset)?;
                    work.release();
                    Err(failure.error)
                }
                Err(failure) => Err(failure.error),
                Ok(image) => {
                    let key = work.location.key;
                    let payload_end = RECORD_HEADER_LEN.checked_add(payload.len()).ok_or_else(invalid)?;
                    if image.get(RECORD_HEADER_LEN..payload_end) != Some(payload)
                        || payload.len() as u64 != work.location.payload_len
                    { return Err(invalid()); }
                    work.span.verify_settled_selectors(&self.current_file, &self.root)?;
                    work.receipt.verify_checkpoint_predecessor(&self.current_file, &self.root)?;
                    // A terminal is custody evidence, not readback. Match
                    // all frame bytes (including integrity trailer and
                    // zero stop) before advancing any Store bookkeeping.
                    let mut scratch = [0; 32 * 1024];
                    let mut at = work.location.record_offset;
                    for chunk in image.chunks(scratch.len()) {
                        let actual = &mut scratch[..chunk.len()];
                        RawPositionedIo::SingleAttempt.read_at(&self.current_file, actual, at)
                            .map_err(|error| io_error("verify raw repair body", &self.root, error))?;
                        if actual != chunk { return Err(invalid()); }
                        at += chunk.len() as u64;
                    }
                    let path = segment_path(&self.segments_dir, self.current_segment_id);
                    self.enospc_bytes_written = self.enospc_bytes_written.saturating_add(work.location.payload_len);
                    self.segment_record_digests.push(work.digest);
                    #[cfg(test)]
                    { self.block_device_tail_terminator_writes += 1; }
                    self.verify_block_device_tail_terminator(work.end)?;
                    let at = self.finish_store_append(work.location, work.end, false, AppendMode::Ordinary, &path)?;
                    let lifetime = ReceiptBoundPhysicalLifetime::from_location(key, at);
                    let object = self.finish_store_put(at, lifetime, work.next, payload, 0, true, PutReplication::Ordinary)?;
                    let object = self.finish_authorized_put(key, payload, true, false, object)?;
                    work.release();
                    Ok(object)
                }
            }
        })();
        if result.is_err() && !work.joined { self.fence_raw_checkpoint_predecessor(); }
        result
    }
}
