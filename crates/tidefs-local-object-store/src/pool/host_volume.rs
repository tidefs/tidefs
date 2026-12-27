// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Hosted volume work. The owner selects the roster and grants the
//! lease; only an exact terminal reply releases a submitted physical pin.
use super::*;
use crate::host_io::{Completion, HostIo, Image, Lane, Pending, MAX_IMAGE};
use crate::store::{io_error, RawReadLease, RawReadSource};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::io;
use std::time::Instant;

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "hosted volume observation does not match the selected record" }
}

impl PendingHostBody {
    /// Only the synchronous block carrier waits here. The owner must have
    /// released its turn. A wake is a reason to poll, not a completion.
    pub fn wait_volume_ready(&self, deadline: Instant) -> io::Result<()> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
            let socket = self.readiness();
            let mut fds = [PollFd::new(&socket, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Err(rustix::io::Errno::INTR) | Ok(0) => continue,
                Err(error) => return Err(error.into()),
                Ok(_) => return Ok(()),
            }
        }
    }
}

fn wait(pending: &mut Pending) -> io::Result<Completion> {
    wait_until(pending, Instant::now() + Duration::from_secs(30))
}

fn wait_until(pending: &mut Pending, deadline: Instant) -> io::Result<Completion> {
    loop {
        if let Some(result) = pending.poll()? {
            return Ok(result);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
        let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
        let socket = pending.readiness();
        let mut fds = [PollFd::new(&socket, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) | Ok(_) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

/// Keep the WRITE slot charged while the sealed image is still borrowed by
/// volume admission. This is not a placement grant.
pub struct HostedVolumeWrite {
    image: Image,
    _charge: Pending,
}

impl std::ops::Deref for HostedVolumeWrite {
    type Target = [u8];
    fn deref(&self) -> &[u8] { &self.image }
}

/// Keep the original request live through the comparison.
pub fn prepare_hosted_volume_write(host: &HostIo, bytes: &[u8]) -> io::Result<HostedVolumeWrite> {
    let offer = host.reserve(Lane::WriteInput)?.ok_or(io::ErrorKind::WouldBlock)?;
    let mut pending = offer.prepare(bytes)?;
    let Completion::Prepared(prepared) = wait(&mut pending)? else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let digest = prepared.digest();
    let image = prepared.into_image();
    if host.lost() || &image[..] != bytes || digest != *blake3::hash(bytes).as_bytes() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(HostedVolumeWrite { image, _charge: pending })
}

// Even unwinding between transfer and collection cannot release the raw
// generation before the provider has relinquished its read authority.
struct PostedRead<'a> {
    pending: Option<Pending>,
    lease: &'a mut RawReadLease,
}

impl Drop for PostedRead<'_> {
    fn drop(&mut self) {
        if self.pending.as_ref().is_some_and(|pending| !pending.terminal()) {
            self.lease.abandon_hosted_pin();
        }
    }
}

fn read_pair_image(
    host: &HostIo, source: &RawReadSource, lease: &mut RawReadLease,
    birth: RawReceiptIdentity, deadline: Instant, primary: Option<Pending>,
) -> Result<(Image, usize, Pending)> {
    let key = birth.payload.key;
    let check = || -> Result<()> {
        if !source.generation_current() || source.try_hosted_pair(key, placement_receipt_object_key(key))?
            != Some((birth.payload, birth.receipt))
        {
            return Err(invalid());
        }
        Ok(())
    };
    if host.lost() || Instant::now() >= deadline { return Err(invalid()); }
    check()?;
    let file = source.hosted_file.as_ref().ok_or_else(invalid)?;
    let body = lease.hosted_range(birth.payload).ok_or_else(invalid)?;
    let copy = lease.hosted_range(birth.receipt).ok_or_else(invalid)?;
    if birth.receipt.payload_len > 4096 || body.1.saturating_add(copy.1) > MAX_IMAGE {
        return Err(invalid());
    }
    let lane = Path::new("host volume READ lane");
    let pending = if let Some(primary) = primary {
        primary.read_mate(file, [body, copy])
    } else {
        let offer = host.reserve(Lane::Read).map_err(|error| io_error("reserve volume read", lane, error))?
            .ok_or_else(|| io_error("reserve volume read", lane, io::ErrorKind::WouldBlock.into()))?;
        offer.read(file, [body, copy])
    }.map_err(|error| io_error("post volume read", lane, error))?;
    let mut posted = PostedRead { pending: Some(pending), lease };
    let result = wait_until(posted.pending.as_mut().expect("posted volume read"), deadline);
    let Completion::Read(image) = result.map_err(|error| io_error("collect volume read", lane, error))? else {
        return Err(invalid());
    };
    check()?;
    if host.lost() || image.len() != body.1 + copy.1 { return Err(invalid()); }
    Ok((image, body.1, posted.pending.take().expect("terminal volume read")))
}

fn read_pair(
    host: &HostIo, source: &RawReadSource, lease: &mut RawReadLease,
    accounting: &crate::device::SingleReadAccounting, birth: RawReceiptIdentity, digest: [u8; 32],
    selected: Option<&PreparedMemberRead>,
) -> Result<Vec<u8>> {
    let (image, boundary, pending) = read_pair_image(host, source, lease, birth, Instant::now() + Duration::from_secs(30), None)?;
    drop(pending);
    let key = birth.payload.key;
    let (body_frame, copy_frame) = image.split_at(boundary);
    accounting.observe((|| {
        let receipt = if let Some(row) = selected {
            let (wire, _) = lease.verify_positioned_frame(&row.copy, copy_frame)?.ok_or_else(invalid)?;
            decode_strict_receipt(&wire, key)?
        } else {
            let (wire, _) = lease.verify_hosted_frame(birth.receipt, copy_frame)?;
            decode_strict_receipt(wire, key)?
        };
        let [target] = receipt.targets.as_slice() else { return Err(invalid()); };
        if receipt.policy != (PoolRedundancyPolicy::Replicated { copies: 1 })
            || receipt.epoch != birth.topology || target.device_guid != birth.member
            || receipt.payload_digest != digest || target.stored_digest != digest
            || receipt.payload_len != birth.payload.payload_len || host.lost()
        {
            return Err(invalid());
        }
        if let Some(row) = selected {
            let (bytes, _) = lease.verify_positioned_frame(&row.payload, body_frame)?.ok_or_else(invalid)?;
            verify_detached_payload(&bytes, &receipt)?;
            Ok(bytes)
        } else {
            let (payload, _) = lease.verify_hosted_frame(birth.payload, body_frame)?;
            verify_detached_payload(payload, &receipt)?;
            Ok(payload.to_vec())
        }
    })())
}

impl PreparedMemberNodeWalk {
    /// Detached flush-map traversal has the same owner rejoin as the
    /// original pinned walk. Do not retry a failed hosted observation.
    pub fn read_hosted_flush_map(
        mut self, host: &HostIo, level: u8, budget: usize,
        select: impl FnMut(&[u8], u8, u64, MapReference) -> Option<MapEdges>,
    ) -> Result<(ObservedMemberNode, [Option<ObservedMemberNode>; Self::MAX_TWO_PATH_FLUSH_DESCENDANTS])> {
        let root = self.root.birth;
        let mut failure = None;
        let path = walk_map_descendants(level, budget, (root.payload.key, self.root.digest), |reference| {
            self.reader.hosted_node(host, root, reference, &mut failure)
        }, select);
        path.ok_or_else(|| failure.unwrap_or_else(invalid))
    }

    /// Keep the original map traversal, including shared paths, depth and
    /// cycle limits. Every edge is chosen from the authenticated parent.
    pub fn read_hosted_volume_paths(
        mut self, host: &HostIo, level: u8,
        select: impl FnMut(&[u8], u8, [bool; 2], MapReference) -> Option<[Option<MapReference>; 2]>,
    ) -> Result<ObservedTwoPaths<ObservedMemberNode>> {
        let root = self.root.birth;
        let mut failure = None;
        let path = read_two_node_paths(level, (root.payload.key, self.root.digest), |reference| {
            self.reader.hosted_node(host, root, reference, &mut failure)
        }, select);
        path.ok_or_else(|| failure.unwrap_or_else(invalid))
    }
}

impl PinnedMemberNodeReader {
    fn hosted_node(&mut self, host: &HostIo, root: RawReceiptIdentity, (key, digest): MapReference,
        failure: &mut Option<StoreError>,
    ) -> Option<(ObservedMemberNode, Vec<u8>)> {
        let birth = if key == root.payload.key { root } else { self.edge_birth(root, key)? };
        if birth.payload.payload_len > DETACHED_MEMBER_METADATA_LIMIT { return None; }
        let bytes = match read_pair(host, &self.raw, &mut self.lease, &self.accounting, birth, digest, None) {
            Ok(bytes) => bytes,
            Err(error) => { *failure = Some(error); return None; }
        };
        let checksum = self.read_checksum.then(|| tidefs_checksum_tree::ObjectDigest::compute(
            &bytes, &tidefs_checksum_tree::DomainTag::ReadVerify.derive_key(),
        ));
        Some((ObservedMemberNode { birth, checksum }, bytes))
    }
}

impl PreparedMirrorMapPair {
    /// Both pinned readers authenticate every traversed node before any
    /// successor is decoded. Mounted READ carries exactly one map.
    pub fn read_hosted_volume_paths(
        mut self, host: &HostIo, level: u8,
        select: impl FnMut(&[u8], u8, [bool; 2], MapReference) -> Option<[Option<MapReference>; 2]>,
    ) -> Result<ObservedTwoPaths<ObservedMirrorMapNode>> {
        let root = self.maps[0].filter(|_| self.maps[1].is_none()).ok_or_else(invalid)?;
        let ceiling = self.reserved_generation;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut failure = None;
        let result = read_two_node_paths(level, (root.copies[0].payload.key, root.digest), |(key, digest)| {
            let births = if key == root.copies[0].payload.key { root.copies } else {
                [self.readers[0].edge_birth(root.copies[0], key)?, self.readers[1].edge_birth(root.copies[1], key)?]
            };
            if births.iter().any(|birth| birth.payload.payload_len > DETACHED_MEMBER_METADATA_LIMIT) { return None; }
            let checksum = self.readers.iter().any(|reader| reader.read_checksum);
            match read_mirror_pair(host, &mut self.readers, births, digest, ceiling, None, deadline) {
                Ok(bytes) => {
                    let checksum = checksum.then(|| tidefs_checksum_tree::ObjectDigest::compute(
                        &bytes, &tidefs_checksum_tree::DomainTag::ReadVerify.derive_key(),
                    ));
                    Some((ObservedMirrorMapNode { births, digest, checksum }, bytes))
                }
                Err(error) => { failure = Some(error); None }
            }
        }, select);
        result.ok_or_else(|| failure.unwrap_or_else(invalid))
    }
}

fn read_mirror_pair(
    host: &HostIo, readers: &mut [PinnedMemberNodeReader; 2], births: [RawReceiptIdentity; 2],
    digest: [u8; 32], ceiling: u64, slots: Option<&[MirrorAllocationSlots; 2]>, deadline: Instant,
) -> Result<Vec<u8>> {
    let read = |reader: &mut PinnedMemberNodeReader, side: usize, primary| {
        let birth = births[side];
        let (image, boundary, pending) = read_pair_image(host, &reader.raw, &mut reader.lease, birth, deadline, primary)?;
        let (body_frame, copy_frame) = image.split_at(boundary);
        reader.accounting.observe((|| {
            if let Some(slots) = slots {
                let slot = &slots[side];
                let (body, _) = reader.lease.verify_positioned_frame(&slot.payload, body_frame)?.ok_or_else(invalid)?;
                let (wire, _) = reader.lease.verify_positioned_frame(&slot.receipt, copy_frame)?.ok_or_else(invalid)?;
                Ok((body, wire, pending))
            } else {
                let (body, _) = reader.lease.verify_hosted_frame(birth.payload, body_frame)?;
                let (wire, _) = reader.lease.verify_hosted_frame(birth.receipt, copy_frame)?;
                Ok((body.to_vec(), wire.to_vec(), pending))
            }
        })())
    };
    let (body, wire, primary) = read(&mut readers[0], 0, None)?;
    verify_mirror_volume_receipt(&wire, &body, births, digest, ceiling)?;
    let (peer, peer_wire, mate) = read(&mut readers[1], 1, Some(primary))?;
    drop(mate);
    if peer_wire != wire || peer != body || host.lost() { return Err(invalid()); }
    for (reader, birth) in readers.iter().zip(births) {
        let key = birth.payload.key;
        if !reader.raw.generation_current() || reader.raw.try_hosted_pair(key, placement_receipt_object_key(key))?
            != Some((birth.payload, birth.receipt))
        { return Err(invalid()); }
    }
    Ok(body)
}

fn verify_mirror_volume_receipt(wire: &[u8], body: &[u8], births: [RawReceiptIdentity; 2], digest: [u8; 32], ceiling: u64) -> Result<()> {
    let receipt = decode_strict_receipt(wire, births[0].payload.key)?;
    if receipt.policy != (PoolRedundancyPolicy::Replicated { copies: 2 })
        || receipt.generation > ceiling || receipt.payload_digest != digest
        || !births.iter().enumerate().all(|(index, birth)| {
            receipt.epoch == birth.topology && receipt.payload_len == birth.payload.payload_len
                && receipt.targets.iter().any(|target| target.device_guid == birth.member
                    && target.device_index as usize == index && target.stored_digest == digest)
        })
    { return Err(invalid()); }
    verify_detached_payload(body, &receipt)
}

/// Only published, digest-bound rows may use this route. Keep the original
/// planner's limits and read-only descriptor, not a writable member duplicate.
pub struct HostedVolumeReads(VolumeReaders);

enum VolumeReaders {
    Singleton { plan: PreparedMemberReads, source: RawReadSource, births: Vec<RawReceiptIdentity> },
    Mirror { readers: Box<[PinnedMemberNodeReader; 2]>, rows: Vec<MirrorVolumeRow>, ceiling: u64 },
}

struct MirrorVolumeRow {
    births: [RawReceiptIdentity; 2],
    slots: [MirrorAllocationSlots; 2],
    digest: [u8; 32],
}

impl Pool {
    /// Rejoin the hosted prefix under the same owner that will publish its
    /// remaining dependencies. Use normal immutable prepublication checks,
    /// including pending deletion refusal, not a serving read or cache hit.
    pub fn rejoin_hosted_volume_body(&self, key: ObjectKey, expected: &[u8], generation: u64)
        -> Result<PlacementReceipt>
    {
        if self.raw_singleton_has_subject_handoff(key) || self.raw_receipt_identity(IoClass::Data, key).is_none() {
            return Err(invalid());
        }
        let (bytes, receipt) = self.read_prepublication_input(IoClass::Data, key)?.ok_or_else(invalid)?;
        if bytes != expected || receipt.generation != generation { return Err(invalid()); }
        Ok(receipt)
    }

    pub fn bind_hosted_volume_reads(&self, plan: PreparedMemberReads) -> Result<HostedVolumeReads> {
        let [device] = self.devices.as_slice() else { return Err(invalid()); };
        let member = device.store();
        let source = member.raw_read_source()?.ok_or_else(invalid)?;
        if !plan.lease.belongs_to(member) || source.hosted_file.is_none() { return Err(invalid()); }
        let mut births = Vec::with_capacity(plan.plans.len());
        for row in &plan.plans {
            let PreparedReadReceipt::PublishedDigest { key, epoch, member: guid, .. } = &row.receipt else {
                return Err(invalid());
            };
            let birth = self.raw_receipt_identity(IoClass::Data, *key).ok_or_else(invalid)?;
            if birth.topology != *epoch || birth.member != *guid
                || !row.payload.is_at(birth.payload) || !row.copy.is_at(birth.receipt)
                || !row.payload.checksum_is_current(member) || !row.copy.checksum_is_current(member)
            {
                return Err(invalid());
            }
            births.push(birth);
        }
        Ok(HostedVolumeReads(VolumeReaders::Singleton { plan, source, births }))
    }

    /// Layout only, not a promise that a parked selector exposes slots.
    pub fn hosted_volume_read_layout_supported(&self) -> bool {
        self.has_single_raw_checkpoint_inventory() || self.has_hosted_mirror_volume_read_layout()
    }

    pub fn hosted_mirror_volume_read_view_current(&self) -> bool {
        self.has_hosted_mirror_volume_read_layout()
            && self.devices.iter().all(|member| member.store().hosted_mirror_read_slots_available())
    }

    fn has_hosted_mirror_volume_read_layout(&self) -> bool {
        !self.read_only && self.has_hosted_mirror_read_layout() && self.label_lifecycle.is_none()
            && self.config.devices.iter().all(|member| member.encryption.is_none() && member.compression.is_none())
    }

    /// Never change the ordinary mirror planner's authority. The hosted
    /// carrier additionally requires retained read-only media descriptions.
    pub fn prepare_hosted_mirror_volume_map(&self, key: ObjectKey, digest: [u8; 32]) -> Result<Option<PreparedMirrorMapPair>> {
        if !self.hosted_mirror_volume_read_view_current() { return Ok(None); }
        self.prepare_mirror_map_pair([Some((key, digest)), None])
    }

    pub fn bind_hosted_mirror_volume_reads(&self, bindings: &[(ObjectKey, [u8; 32], u64)]) -> Result<HostedVolumeReads> {
        if !self.hosted_mirror_volume_read_view_current() || !(1..=16).contains(&bindings.len())
        { return Err(invalid()); }
        let mut rows = Vec::with_capacity(bindings.len());
        let mut remaining = [2 * 1024 * 1024_u64; 2];
        for &(key, digest, len) in bindings {
            if !(1..=64 * 1024).contains(&len) { return Err(invalid()); }
            let births = self.raw_mirror_receipt_identities(IoClass::Data, key).ok_or_else(invalid)?;
            let slot = |idx: usize| -> Result<_> {
                let birth = births[idx];
                let store = self.devices[idx].store();
                let payload = store.leased_raw_record(key).ok_or_else(invalid)?;
                let receipt = store.leased_raw_record(placement_receipt_object_key(key)).ok_or_else(invalid)?;
                if !payload.is_at(birth.payload) || !receipt.is_at(birth.receipt)
                    || birth.payload.payload_len != len || birth.receipt.payload_len > 4096
                { return Err(invalid()); }
                Ok(MirrorAllocationSlots { payload, receipt })
            };
            for (birth, remaining) in births.iter().zip(&mut remaining) {
                let bytes = LocalObjectStore::checked_record_total_len_u64(birth.payload.payload_len)
                    .saturating_add(LocalObjectStore::checked_record_total_len_u64(birth.receipt.payload_len));
                *remaining = remaining.checked_sub(bytes).ok_or_else(invalid)?;
            }
            rows.push(MirrorVolumeRow { births, digest, slots: [slot(0)?, slot(1)?] });
        }
        let reader = |idx: usize| Self::pin_member_node_reader_at(&self.devices[idx])?
            .filter(|r| r.raw.hosted_file.is_some()).ok_or_else(invalid);
        let readers = Box::new([reader(0)?, reader(1)?]);
        Ok(HostedVolumeReads(VolumeReaders::Mirror { readers, rows, ceiling: self.reserved_placement_receipt_generation_through }))
    }
}

impl HostedVolumeReads {
    pub fn read(self, host: &HostIo) -> Result<(Vec<Vec<u8>>, Vec<RawProtectionIdentity>)> {
        match self.0 {
            VolumeReaders::Singleton { mut plan, source, births } => {
                let mut rows = Vec::with_capacity(births.len());
                for (row, &birth) in plan.plans.iter().zip(&births) {
                    let PreparedReadReceipt::PublishedDigest { digest, .. } = &row.receipt else { return Err(invalid()); };
                    rows.push(read_pair(host, &source, &mut plan.lease, &plan.accounting, birth, *digest, Some(row))?);
                }
                Ok((rows, births.into_iter().map(RawProtectionIdentity::Singleton).collect()))
            }
            VolumeReaders::Mirror { mut readers, rows, ceiling } => {
                let deadline = Instant::now() + Duration::from_secs(30);
                let mut data = Vec::with_capacity(rows.len());
                let mut births = Vec::with_capacity(rows.len());
                for row in rows {
                    data.push(read_mirror_pair(host, &mut readers, row.births, row.digest, ceiling, Some(&row.slots), deadline)?);
                    births.push(RawProtectionIdentity::Mirror(Box::new(row.births)));
                }
                Ok((data, births))
            }
        }
    }
}

impl Pool {
    pub fn hosted_volume_births_current(&self, births: &[RawProtectionIdentity]) -> bool {
        births.iter().all(|birth| {
            let key = match birth {
                RawProtectionIdentity::Singleton(row) => row.payload.key,
                RawProtectionIdentity::Mirror(rows) => rows[0].payload.key,
            };
            self.raw_protection_identity(IoClass::Data, key).as_ref() == Some(birth)
        })
    }
}
