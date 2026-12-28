// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Hosted volume work. The owner selects the roster and grants the
//! lease; only an exact terminal reply releases a submitted physical pin.
use super::*;
use super::host_record::{CheckedImage, Expectation, Placement, Reference, Verification, terminal_read_error};
use crate::host_io::{Completion, HostIo, Image, Lane, Pending, ReturnedRead, MAX_IMAGE};
use crate::store::{io_error, HostedPair, LeasedRawRecord, RawReadLease, RawReadSource};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::fs::File;
use std::io;
use std::os::fd::BorrowedFd;
use std::time::Instant;

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "hosted volume observation does not match the selected record" }
}

impl HostIo {
    /// A readiness hint never consumes the terminal reply. Also observe
    /// registration HUP without reading the protected liveness socket.
    pub fn wait_volume_event(&self, ready: Option<BorrowedFd<'_>>, deadline: Instant) -> io::Result<()> {
        let closed = || io::Error::from(io::ErrorKind::NotConnected);
        loop {
            let live = self.liveness().ok_or_else(closed)?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            let bound = if ready.is_none() { left.min(Duration::from_millis(1)) } else { left };
            let timeout = Timespec { tv_sec: bound.as_secs() as _, tv_nsec: bound.subsec_nanos() as _ };
            let mut fds = [PollFd::new(&live, PollFlags::empty()), PollFd::new(&live, PollFlags::empty())];
            if let Some(ref fd) = ready { fds[1] = PollFd::new(fd, PollFlags::IN); }
            match poll(&mut fds, Some(&timeout)) {
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
                Ok(_) if self.lost() || !fds[0].revents().is_empty() => {
                    self.disconnect();
                    return Err(closed());
                }
                Ok(0) if ready.is_some() => continue,
                Ok(_) => return Ok(()),
            }
        }
    }
}

impl PendingHostBody {
    pub fn wait_volume_ready(&self, deadline: Instant) -> io::Result<()> {
        self.volume_host().wait_volume_event(self.completion_readiness(), deadline)
    }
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
pub fn prepare_hosted_volume_write(host: &HostIo, bytes: &[u8], deadline: Instant) -> io::Result<HostedVolumeWrite> {
    if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
    let offer = host.reserve(Lane::WriteInput)?.ok_or(io::ErrorKind::WouldBlock)?;
    if !(1..=MAX_IMAGE).contains(&bytes.len()) { return Err(io::ErrorKind::InvalidInput.into()); }
    // Keep staging memory charged to its original lane, but don't post
    // a request whose CPU-side image construction crossed the deadline.
    let input = Image::copy_from(bytes)?;
    if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
    let mut pending = offer.prepare_image(input)?;
    let Completion::Prepared(prepared) = wait_until(&mut pending, deadline)? else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let digest = prepared.digest();
    let image = prepared.into_image();
    if host.lost() || &image[..] != bytes || digest != *blake3::hash(bytes).as_bytes() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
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

// A refused reservation is known not to have posted anything. Wait only
// for that case; an offer/post/terminal error is never a retry token.
fn reserve_volume_read(host: &HostIo, deadline: Instant) -> io::Result<crate::host_io::Offer> {
    loop {
        if host.lost() { return Err(io::ErrorKind::BrokenPipe.into()); }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
        if let Some(offer) = host.reserve(Lane::Read)? { return Ok(offer); }
        std::thread::sleep(left.min(Duration::from_millis(1)));
    }
}

/// The volume wire owner supplies the encoded maxima for its two node roles.
/// They never change the limit for another metadata carrier.
#[derive(Clone, Copy)]
pub struct HostedVolumeNodeBounds {
    pub branch: u64,
    pub leaf: u64,
}

// The generic two-path walker asks the authenticated parent for each edge.
// Record its child's role before allowing the bounded frame read.
fn walk_volume_nodes<N>(level: u8, root: MapReference, bounds: HostedVolumeNodeBounds,
    mut read: impl FnMut(MapReference, u64) -> Option<(N, Vec<u8>)>,
    mut select: impl FnMut(&[u8], u8, [bool; 2], MapReference) -> Option<[Option<MapReference>; 2]>,
) -> Option<ObservedTwoPaths<N>> {
    // All reads are ordered by the generic walk. Only the authenticated
    // final branch can nominate a leaf, including on the second path.
    let leaves = std::cell::Cell::new([None::<MapReference>; 2]);
    read_two_node_paths(level, root, |reference| {
        let leaf = leaves.get().contains(&Some(reference));
        read(reference, if leaf { bounds.leaf } else { bounds.branch })
    }, |bytes, level, active, reference| {
        let children = select(bytes, level, active, reference)?;
        if level == 0 {
            let mut selected = leaves.get();
            for i in 0..2 { if active[i] { selected[i] = children[i]; } }
            leaves.set(selected);
        }
        Some(children)
    })
}

fn excluded_edge() -> StoreError {
    StoreError::InvalidOptions { reason: "selected volume edge is excluded by the current append" }
}

fn sample_volume_pair(source: &RawReadSource, birth: RawReceiptIdentity) -> Result<bool> {
    let key = birth.payload.key;
    if !source.generation_current() { return Err(invalid()); }
    match source.hosted_pair(key, placement_receipt_object_key(key))? {
        HostedPair::Current(pair) if pair == (birth.payload, birth.receipt) && source.generation_current() => Ok(true),
        HostedPair::Pending => Ok(false),
        HostedPair::Excluded => Err(excluded_edge()),
        HostedPair::Absent | HostedPair::Current(_) => Err(invalid()),
    }
}

fn wait_volume_witness<T>(deadline: Instant, mut sample: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io_error("recheck host volume read", Path::new("host volume READ lane"), io::ErrorKind::TimedOut.into()));
        }
        if let Some(result) = sample()? { return Ok(result); }
        std::thread::sleep(left.min(Duration::from_millis(1)));
    }
}

// Only a pending local witness waits. A changed/excluded pair is not a
// transport failure, and never authorizes repeating a sent transfer.
fn recheck_volume_pair(source: &RawReadSource, birth: RawReceiptIdentity, deadline: Instant) -> Result<()> {
    wait_volume_witness(deadline, || Ok(sample_volume_pair(source, birth)?.then_some(())))
}

enum ReadTurn {
    Singleton,
    First(crate::host_io::Offer, [(u64, usize); 2]),
    Mate(ReturnedRead),
}

type VolumeRanges = [(u64, usize); 2];

fn qualify_volume_read<'a>(host: &HostIo, source: &'a RawReadSource, lease: &RawReadLease,
    birth: RawReceiptIdentity) -> Result<(&'a File, VolumeRanges)>
{
    let file = source.hosted_file.as_ref().ok_or_else(invalid)?.loan(host)?;
    let body = lease.hosted_range(birth.payload).ok_or_else(invalid)?;
    let receipt = lease.hosted_range(birth.receipt).ok_or_else(invalid)?;
    if birth.receipt.payload_len > 4096 || body.1.saturating_add(receipt.1) > MAX_IMAGE { return Err(invalid()); }
    Ok((file, [body, receipt]))
}

fn read_pair_image(
    host: &HostIo, source: &RawReadSource, lease: &mut RawReadLease,
    birth: RawReceiptIdentity, target: (&File, VolumeRanges), deadline: Instant, turn: ReadTurn,
) -> Result<(Image, usize, ReturnedRead)> {
    let check = || recheck_volume_pair(source, birth, deadline);
    if host.lost() { return Err(invalid()); }
    if Instant::now() >= deadline {
        return Err(io_error("host volume read deadline", Path::new("host volume READ lane"), io::ErrorKind::TimedOut.into()));
    }
    // The mirror's first offer is minted only after both member samples.
    // Do not park that empty READ port on a second local wait.
    if !matches!(&turn, ReadTurn::First(..)) { check()?; }
    let (file, [body, copy]) = target;
    if Instant::now() >= deadline { return Err(volume_map_timeout()); }
    let lane = Path::new("host volume READ lane");
    let needs_mate = matches!(&turn, ReadTurn::First(..));
    let pending = match turn {
        ReadTurn::Mate(primary) => {
            if !primary.issuing_host().same_import(host) { return Err(invalid()); }
            primary.into_mate().ok_or_else(invalid)?.read_mate(file, [body, copy])
        }
        ReadTurn::First(offer, mate) => offer.read_framed(file, [body, copy], None, Some(mate)),
        ReadTurn::Singleton => {
            let offer = reserve_volume_read(host, deadline).map_err(|error| io_error("reserve volume read", lane, error))?;
            check()?;
            if Instant::now() >= deadline { return Err(volume_map_timeout()); }
            offer.read(file, [body, copy])
        }
    }.map_err(|error| io_error("post volume read", lane, error))?;
    let mut posted = PostedRead { pending: Some(pending), lease };
    let result = wait_until(posted.pending.as_mut().expect("posted volume read"), deadline);
    let Completion::Read(image) = result.map_err(|error| io_error("collect volume read", lane, terminal_read_error(error)))? else {
        return Err(invalid());
    };
    check()?;
    if host.lost() || image.len() != body.1 + copy.1 { return Err(invalid()); }
    let charge = posted.pending.take().expect("terminal volume read").returned(needs_mate, &mut None)
        .map_err(|error| io_error("fund terminal volume read", lane, error))?;
    Ok((image, body.1, charge))
}

fn read_pair(
    host: &HostIo, source: &RawReadSource, lease: &mut RawReadLease,
    accounting: &crate::device::SingleReadAccounting, birth: RawReceiptIdentity, digest: [u8; 32],
    selected: Option<(&LeasedRawRecord, &LeasedRawRecord)>, deadline: Instant,
) -> Result<CheckedImage> {
    let target = qualify_volume_read(host, source, lease, birth)?;
    let input = read_pair_image(host, source, lease, birth, target, deadline, ReadTurn::Singleton)?;
    let placement = Placement {
        epoch: birth.topology, member: birth.member, mirror: None, reference: Reference::Volume(digest),
    };
    let (image, _charge) = accounting.observe(Verification::start(lease, (birth.payload, birth.receipt), input,
        selected, Expectation::Parent { placement, with_leaf: false })
        .and_then(|job| job.until(host, deadline)))?;
    if host.lost() { return Err(invalid()); }
    recheck_volume_pair(source, birth, deadline)?;
    Ok(image)
}

impl PreparedMemberNodeWalk {
    /// Detached flush-map traversal has the same owner rejoin as the
    /// original pinned walk. Do not retry a failed hosted observation.
    pub fn read_hosted_flush_map(
        self, host: &HostIo, level: u8, budget: usize,
        select: impl FnMut(&[u8], u8, u64, MapReference) -> Option<MapEdges>,
    ) -> Result<(ObservedMemberNode, [Option<ObservedMemberNode>; Self::MAX_TWO_PATH_FLUSH_DESCENDANTS])> {
        self.read_hosted_flush_map_until(host, level, budget, Instant::now() + Duration::from_secs(30), select)
    }

    pub fn read_hosted_flush_map_until(
        mut self, host: &HostIo, level: u8, budget: usize, deadline: Instant,
        select: impl FnMut(&[u8], u8, u64, MapReference) -> Option<MapEdges>,
    ) -> Result<(ObservedMemberNode, [Option<ObservedMemberNode>; Self::MAX_TWO_PATH_FLUSH_DESCENDANTS])> {
        let root = self.root.birth;
        let mut failure = None;
        let path = walk_map_descendants(level, budget, (root.payload.key, self.root.digest), |reference| {
            if Instant::now() >= deadline {
                failure = Some(volume_map_timeout());
                return None;
            }
            self.reader.hosted_node(host, root, reference, DETACHED_MEMBER_METADATA_LIMIT, deadline, &mut failure)
        }, select);
        path.ok_or_else(|| failure.unwrap_or_else(invalid))
    }

    /// Keep the original map traversal, including shared paths, depth and
    /// cycle limits. Every edge is chosen from the authenticated parent.
    pub fn read_hosted_volume_paths(
        mut self, host: &HostIo, level: u8, bounds: HostedVolumeNodeBounds, deadline: Instant,
        select: impl FnMut(&[u8], u8, [bool; 2], MapReference) -> Option<[Option<MapReference>; 2]>,
    ) -> Result<ObservedTwoPaths<ObservedMemberNode>> {
        let root = self.root.birth;
        let mut failure = None;
        let path = walk_volume_nodes(level, (root.payload.key, self.root.digest), bounds, |reference, limit| {
            self.reader.hosted_node(host, root, reference, limit, deadline, &mut failure)
        }, select);
        path.ok_or_else(|| failure.unwrap_or_else(invalid))
    }
}

impl PinnedMemberNodeReader {
    fn sample_hosted_edge(&self, root: RawReceiptIdentity, key: ObjectKey) -> Result<Option<RawReceiptIdentity>> {
        if key == Pool::canonical_root_key() || crate::is_pool_placement_scan_internal_key(key)
            || crate::store::is_strict_pool_authority_key(key) || key == root.payload.key
            || !self.raw.generation_current() { return Err(invalid()); }
        match self.raw.hosted_pair(key, placement_receipt_object_key(key))? {
            HostedPair::Current((payload, receipt)) => Ok(Some(RawReceiptIdentity { payload, receipt, ..root })),
            HostedPair::Pending => Ok(None),
            HostedPair::Excluded => Err(excluded_edge()),
            HostedPair::Absent => Err(invalid()),
        }
    }

    fn hosted_node(&mut self, host: &HostIo, root: RawReceiptIdentity, (key, digest): MapReference,
        limit: u64, deadline: Instant, failure: &mut Option<StoreError>,
    ) -> Option<(ObservedMemberNode, Vec<u8>)> {
        let birth = if key == root.payload.key { root } else {
            match wait_volume_witness(deadline, || self.sample_hosted_edge(root, key)) {
                Ok(birth) => birth,
                Err(error) => { *failure = Some(error); return None; }
            }
        };
        if !(1..=limit).contains(&birth.payload.payload_len) { return None; }
        let bytes = match read_pair(host, &self.raw, &mut self.lease, &self.accounting, birth, digest, None, deadline) {
            Ok(image) => image.bytes().to_vec(),
            Err(error) => { *failure = Some(error); return None; }
        };
        let checksum = self.read_checksum.then(|| tidefs_checksum_tree::ObjectDigest::compute(
            &bytes, &tidefs_checksum_tree::DomainTag::ReadVerify.derive_key(),
        ));
        Some((ObservedMemberNode { birth, checksum }, bytes))
    }
}

impl PreparedMirrorMapPair {
    /// A serial FLUSH pins exactly one map on both members. This is a
    /// pre-post transport capability, not proof that any record is live.
    pub fn supports_hosted_flush_map(&self) -> bool {
        self.maps[0].is_some() && self.maps[1].is_none()
            && self.readers.iter().all(|reader| reader.raw.hosted_file.is_some())
    }

    /// Use the same bounded descendant traversal and mirror corroboration
    /// as the ordinary map readers. The caller still owes owner rejoin.
    pub fn read_hosted_flush_map_until(
        mut self, host: &HostIo, level: u8, budget: usize, deadline: Instant,
        select: impl FnMut(&[u8], u8, u64, MapReference) -> Option<MapEdges>,
    ) -> Result<(ObservedMirrorMapNode, [Option<ObservedMirrorMapNode>; PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS])> {
        if !self.supports_hosted_flush_map() { return Err(invalid()); }
        let root = self.maps[0].ok_or_else(invalid)?;
        let mut failure = None;
        let result = walk_map_descendants(level, budget, (root.copies[0].payload.key, root.digest), |reference| {
            self.hosted_volume_node(host, root, reference, DETACHED_MEMBER_METADATA_LIMIT, deadline, &mut failure)
        }, select).ok_or_else(|| failure.unwrap_or_else(invalid))?;
        if Instant::now() >= deadline { return Err(volume_map_timeout()); }
        if host.lost() { return Err(invalid()); }
        Ok(result)
    }

    /// Both pinned readers authenticate every traversed node before any
    /// successor is decoded. Mounted READ carries exactly one map.
    pub fn read_hosted_volume_paths(
        mut self, host: &HostIo, level: u8, bounds: HostedVolumeNodeBounds, deadline: Instant,
        select: impl FnMut(&[u8], u8, [bool; 2], MapReference) -> Option<[Option<MapReference>; 2]>,
    ) -> Result<ObservedTwoPaths<ObservedMirrorMapNode>> {
        let root = self.maps[0].filter(|_| self.maps[1].is_none()).ok_or_else(invalid)?;
        let mut failure = None;
        let result = walk_volume_nodes(level, (root.copies[0].payload.key, root.digest), bounds, |reference, limit| {
            self.hosted_volume_node(host, root, reference, limit, deadline, &mut failure)
        }, select);
        result.ok_or_else(|| failure.unwrap_or_else(invalid))
    }

    fn hosted_volume_node(&mut self, host: &HostIo, root: MirrorMapRoot, (key, digest): MapReference,
        limit: u64, deadline: Instant, failure: &mut Option<StoreError>,
    ) -> Option<(ObservedMirrorMapNode, Vec<u8>)> {
        if Instant::now() >= deadline { *failure = Some(volume_map_timeout()); return None; }
        let births = if key == root.copies[0].payload.key { root.copies } else {
            match wait_volume_witness(deadline, || {
                let a = self.readers[0].sample_hosted_edge(root.copies[0], key)?;
                let b = self.readers[1].sample_hosted_edge(root.copies[1], key)?;
                Ok(a.zip(b).map(|(a, b)| [a, b]))
            }) {
                Ok(births) => births,
                Err(error) => { *failure = Some(error); return None; }
            }
        };
        if births.iter().any(|birth| !(1..=limit).contains(&birth.payload.payload_len)) { return None; }
        let checksum = self.readers.iter().any(|reader| reader.read_checksum);
        match read_mirror_pair(host, &mut self.readers, births, digest, self.reserved_generation, None, deadline) {
            Ok(image) => {
                let bytes = image.bytes().to_vec();
                let checksum = checksum.then(|| tidefs_checksum_tree::ObjectDigest::compute(
                    &bytes, &tidefs_checksum_tree::DomainTag::ReadVerify.derive_key(),
                ));
                Some((ObservedMirrorMapNode { births, digest, checksum }, bytes))
            }
            Err(error) => { *failure = Some(error); None }
        }
    }
}

fn volume_map_timeout() -> StoreError {
    io_error("wait for hosted volume map", Path::new("Pool volume"), io::ErrorKind::TimedOut.into())
}

fn read_mirror_pair(
    host: &HostIo, readers: &mut [PinnedMemberNodeReader; 2], births: [RawReceiptIdentity; 2],
    digest: [u8; 32], ceiling: u64, slots: Option<&[MirrorAllocationSlots; 2]>, deadline: Instant,
) -> Result<CheckedImage> {
    let [first, second] = births;
    if first.topology != second.topology || first.payload.key != second.payload.key
        || first.payload.payload_len != second.payload.payload_len { return Err(invalid()); }
    let [left, right] = readers;
    let left_target = qualify_volume_read(host, &left.raw, &left.lease, first)?;
    let right_target = qualify_volume_read(host, &right.raw, &right.lease, second)?;
    let mate = right_target.1;
    if let Some(slots) = slots {
        if slots.iter().zip(births).any(|(slot, birth)| !slot.payload.is_at(birth.payload) || !slot.receipt.is_at(birth.receipt)) {
            return Err(invalid());
        }
    }
    let offer = wait_volume_witness(deadline, || {
        if host.lost() { return Err(invalid()); }
        let both = || {
            let a = sample_volume_pair(&left.raw, first)?;
            let b = sample_volume_pair(&right.raw, second)?;
            Ok::<_, StoreError>(a && b)
        };
        if !both()? { return Ok(None); }
        let offer = host.reserve(Lane::Read).map_err(|error| io_error("reserve mirror volume read", Path::new("host volume READ lane"), error))?;
        if offer.is_some() && both()? { Ok(offer) } else { Ok(None) }
    })?;
    let read = |raw: &RawReadSource, lease: &mut RawReadLease, accounting: &crate::device::SingleReadAccounting,
        target: (&File, VolumeRanges), side: usize, turn, expectation| {
        let birth = births[side];
        let input = read_pair_image(host, raw, lease, birth, target, deadline, turn)?;
        let selected = slots.map(|slots| (&slots[side].payload, &slots[side].receipt));
        let result = accounting.observe(Verification::start(lease, (birth.payload, birth.receipt), input, selected, expectation)
            .and_then(|job| job.until(host, deadline)))?;
        recheck_volume_pair(raw, birth, deadline)?;
        Ok::<_, StoreError>(result)
    };
    let placement = Placement {
        epoch: first.topology, member: first.member, mirror: Some((second.member, ceiling)),
        reference: Reference::Volume(digest),
    };
    let (image, primary) = read(&left.raw, &mut left.lease, &left.accounting, left_target,
        0, ReadTurn::First(offer, mate), Expectation::Parent { placement, with_leaf: false })?;
    let (body, _mate) = read(&right.raw, &mut right.lease, &right.accounting, right_target,
        1, ReadTurn::Mate(primary), Expectation::Replica(image))?;
    if host.lost() { return Err(invalid()); }
    recheck_volume_pair(&left.raw, first, deadline)?;
    Ok(body)
}

/// Only published, digest-bound rows use this route. A read pin spans
/// the entire request; row images are verified and consumed one at a time.
pub struct HostedVolumeReads(VolumeReaders);

type VolumeChecksum = Option<[u8; 32]>;

enum VolumeReaders {
    Singleton { reader: Box<PinnedMemberNodeReader>, rows: Vec<SingletonVolumeRow> },
    Mirror { readers: Box<[PinnedMemberNodeReader; 2]>, rows: Vec<MirrorVolumeRow>, ceiling: u64 },
}

struct SingletonVolumeRow {
    birth: RawReceiptIdentity,
    slots: MirrorAllocationSlots,
    checksum: VolumeChecksum,
    digest: [u8; 32],
}

struct MirrorVolumeRow {
    births: [RawReceiptIdentity; 2],
    slots: [MirrorAllocationSlots; 2],
    checksums: [VolumeChecksum; 2],
    digest: [u8; 32],
}

impl HostedVolumeReads {
    // The limit counts distinct source allocations, not bytes read
    // from a member. One aligned logical block can add at most one row.
    pub const MAX_BINDINGS: usize = 256;

    /// In addition to the reply, charge for the larger retained plan plus
    /// the complete set of rejoin witnesses. Never count the frame itself
    /// here: that belongs to the provider port until verification.
    pub fn binding_workspace(blocks: usize) -> u64 {
        use std::mem::size_of;
        let singleton = size_of::<SingletonVolumeRow>();
        let plan = singleton.max(size_of::<MirrorVolumeRow>());
        let witness = size_of::<(RawProtectionIdentity, [VolumeChecksum; 2])>() + size_of::<[RawReceiptIdentity; 2]>();
        (plan + witness) as u64 * blocks as u64
    }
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

    /// The caller still owes digest verification and a same-birth rejoin.
    /// A busy append can lend its predecessor, never its staged record.
    pub(super) fn hosted_volume_birth(&self, key: ObjectKey) -> Option<RawReceiptIdentity> {
        if self.host_selector_busy() {
            return self.hosted_prior_receipt_identity(IoClass::Data, key);
        }
        if !self.raw_receipt_key_eligible(IoClass::Data, key) { return None; }
        let (payload, receipt) = self.raw_primary_store().hosted_selected_evidence(key)?;
        Some(RawReceiptIdentity { member: self.device_guids[0], topology: self.placement_epoch, payload, receipt })
    }

    fn hosted_mirror_births(&self, key: ObjectKey) -> Option<[RawReceiptIdentity; 2]> {
        if !self.hosted_mirror_volume_read_view_current()
            || key == Self::canonical_root_key() || crate::is_pool_placement_scan_internal_key(key)
        { return None; }
        let observe = |index: usize| {
            let member = self.devices[index].store();
            let (payload, receipt) = member.hosted_selected_evidence(key)?;
            Some(RawReceiptIdentity { member: self.device_guids[index], topology: self.placement_epoch, payload, receipt })
        };
        Some([observe(0)?, observe(1)?])
    }

    pub fn bind_hosted_volume_payloads(&self, mirror: bool, bindings: &[(ObjectKey, [u8; 32], u64)])
        -> Result<Option<HostedVolumeReads>>
    {
        if !(1..=HostedVolumeReads::MAX_BINDINGS).contains(&bindings.len())
            || bindings.iter().any(|row| !(1..=64 * 1024).contains(&row.2))
        { return Err(invalid()); }
        if mirror { return self.bind_hosted_mirror_volume_reads(bindings); }
        let [device] = self.devices.as_slice() else { return Err(invalid()); };
        let mut rows = Vec::with_capacity(bindings.len());
        for &(key, digest, len) in bindings {
            let Some(birth) = self.hosted_volume_birth(key) else {
                return if self.host_selector_busy() { Ok(None) } else { Err(invalid()) };
            };
            let (slots, checksum) = Self::volume_allocation_slots(device.store(), birth, len)?;
            rows.push(SingletonVolumeRow { birth, slots, checksum, digest });
        }
        let Some(reader) = Self::pin_member_node_reader_at(device)? else { return Ok(None); };
        if reader.raw.hosted_file.is_none() { return Err(invalid()); }
        Ok(Some(HostedVolumeReads(VolumeReaders::Singleton { reader: Box::new(reader), rows })))
    }

    fn volume_allocation_slots(member: &LocalObjectStore, birth: RawReceiptIdentity, len: u64)
        -> Result<(MirrorAllocationSlots, VolumeChecksum)>
    {
        const GROUP_ROWS: u64 = 16;
        const GROUP_BYTES: u64 = 2 * 1024 * 1024;
        let key = birth.payload.key;
        let payload = member.leased_raw_record(key).ok_or_else(invalid)?;
        let receipt = member.leased_raw_record(placement_receipt_object_key(key)).ok_or_else(invalid)?;
        let frame_bytes = LocalObjectStore::checked_record_total_len_u64(len)
            .saturating_add(LocalObjectStore::checked_record_total_len_u64(birth.receipt.payload_len));
        if !payload.is_at(birth.payload) || !receipt.is_at(birth.receipt)
            || birth.payload.payload_len != len || birth.receipt.payload_len > 4096
            || frame_bytes > GROUP_BYTES / GROUP_ROWS
        { return Err(invalid()); }
        // At most 16 rows per group, each capped at 64 KiB of allocation
        // and 4 KiB of receipt plus both frame headers. This bounds every
        // group below the existing 2 MiB limit without a work-reset loop.
        Ok((MirrorAllocationSlots { payload, receipt }, member.expected_read_checksum(key).map(|sum| sum.0)))
    }

    /// Layout only, not a promise that a parked selector exposes slots.
    pub fn hosted_volume_read_layout_supported(&self) -> bool {
        self.has_single_raw_checkpoint_inventory() || self.has_hosted_mirror_volume_read_layout()
    }

    /// Are the ordinary indexed births available while a selector is parked?
    /// A positive answer is not a pin or proof that a particular key survived.
    pub fn hosted_volume_evidence_available(&self) -> bool {
        if self.has_single_raw_checkpoint_inventory() {
            self.devices[0].store().hosted_read_slots_available()
        } else {
            self.hosted_mirror_volume_read_view_current()
        }
    }

    pub fn hosted_mirror_volume_read_view_current(&self) -> bool {
        self.has_hosted_mirror_volume_read_layout()
            && self.devices.iter().all(|member| member.store().hosted_read_slots_available())
    }

    fn has_hosted_mirror_volume_read_layout(&self) -> bool {
        !self.read_only && self.has_hosted_mirror_read_layout() && self.label_lifecycle.is_none()
            && self.config.devices.iter().all(|member| member.encryption.is_none() && member.compression.is_none())
    }

    /// Never change the ordinary mirror planner's authority. The hosted
    /// carrier additionally requires retained read-only media descriptions.
    pub fn prepare_hosted_mirror_volume_map(&self, key: ObjectKey, digest: [u8; 32], max_node_len: u64) -> Result<Option<PreparedMirrorMapPair>> {
        if !self.has_hosted_mirror_volume_read_layout() { return Err(invalid()); }
        let Some(births) = self.hosted_mirror_births(key) else {
            return if self.host_selector_busy() { Ok(None) } else { Err(invalid()) };
        };
        if births.iter().any(|row| !(1..=max_node_len).contains(&row.payload.payload_len) || row.receipt.payload_len > 4096) {
            return Err(invalid());
        }
        let [first, second] = self.devices.as_slice() else { return Err(invalid()); };
        let Some(left) = Self::pin_member_node_reader_at(first)? else { return Ok(None); };
        let Some(right) = Self::pin_member_node_reader_at(second)? else { return Ok(None); };
        let root = MirrorMapRoot { copies: births, digest };
        Ok(Some(PreparedMirrorMapPair {
            reserved_generation: self.reserved_placement_receipt_generation_through,
            readers: [left, right], maps: [Some(root), None],
        }))
    }

    fn bind_hosted_mirror_volume_reads(&self, bindings: &[(ObjectKey, [u8; 32], u64)]) -> Result<Option<HostedVolumeReads>> {
        if !self.has_hosted_mirror_volume_read_layout() { return Err(invalid()); }
        let mut rows = Vec::with_capacity(bindings.len());
        for &(key, digest, len) in bindings {
            let Some(births) = self.hosted_mirror_births(key) else {
                return if self.host_selector_busy() { Ok(None) } else { Err(invalid()) };
            };
            let (left, first) = Self::volume_allocation_slots(self.devices[0].store(), births[0], len)?;
            let (right, second) = Self::volume_allocation_slots(self.devices[1].store(), births[1], len)?;
            rows.push(MirrorVolumeRow { births, digest, slots: [left, right], checksums: [first, second] });
        }
        let [first, second] = self.devices.as_slice() else { return Err(invalid()); };
        let Some(left) = Self::pin_member_node_reader_at(first)? else { return Ok(None); };
        let Some(right) = Self::pin_member_node_reader_at(second)? else { return Ok(None); };
        if left.raw.hosted_file.is_none() || right.raw.hosted_file.is_none() { return Err(invalid()); }
        let readers = Box::new([left, right]);
        Ok(Some(HostedVolumeReads(VolumeReaders::Mirror { readers, rows, ceiling: self.reserved_placement_receipt_generation_through })))
    }
}

impl HostedVolumeReads {
    /// Lend only the verified payload. Assemble privately as each row
    /// finishes, and revalidate all births before exposing the result.
    pub fn read<E: From<StoreError>>(self, host: &HostIo, deadline: Instant,
        mut accept: impl FnMut(usize, &[u8]) -> std::result::Result<(), E>,
    ) -> std::result::Result<Vec<(RawProtectionIdentity, [Option<[u8; 32]>; 2])>, E> {
        match self.0 {
            VolumeReaders::Singleton { mut reader, rows } => {
                let mut births = Vec::with_capacity(rows.len());
                for (i, row) in rows.into_iter().enumerate() {
                    let image = read_pair(host, &reader.raw, &mut reader.lease, &reader.accounting,
                        row.birth, row.digest, Some((&row.slots.payload, &row.slots.receipt)), deadline)?;
                    accept(i, image.bytes())?;
                    births.push((RawProtectionIdentity::Singleton(row.birth), [row.checksum, None]));
                }
                Ok(births)
            }
            VolumeReaders::Mirror { mut readers, rows, ceiling } => {
                let mut births = Vec::with_capacity(rows.len());
                for (i, row) in rows.into_iter().enumerate() {
                    let image = read_mirror_pair(host, &mut readers, row.births, row.digest, ceiling, Some(&row.slots), deadline)?;
                    accept(i, image.bytes())?;
                    births.push((RawProtectionIdentity::Mirror(Box::new(row.births)), row.checksums));
                }
                Ok(births)
            }
        }
    }
}

// Keep the ordinary, allocation-free owner check on successful rejoin.
// A missing Option is not proof of change: consult the same typed raw cut
// used by the detached carrier before discarding an already paid image.
impl Pool {
    fn retry_volume_birth(&self, index: usize, row: RawReceiptIdentity) -> Result<std::task::Poll<bool>> {
        use std::task::Poll;
        let Some(member) = self.devices.get(index) else { return Ok(Poll::Ready(false)); };
        let Some(source) = member.store().raw_read_source()? else {
            return Ok(if self.host_selector_busy() { Poll::Pending } else { Poll::Ready(false) });
        };
        let key = row.payload.key;
        match source.hosted_pair(key, placement_receipt_object_key(key))? {
            HostedPair::Pending => Ok(Poll::Pending),
            // The witness returned between samples. Defer until the
            // owner's complete eligibility and identity check sees it.
            HostedPair::Current(pair) if pair == (row.payload, row.receipt) => Ok(Poll::Pending),
            HostedPair::Current(_) | HostedPair::Absent | HostedPair::Excluded => Ok(Poll::Ready(false)),
        }
    }

    fn volume_birth(&self, rows: &[RawReceiptIdentity]) -> Result<std::task::Poll<bool>> {
        use std::task::Poll;
        let [first, ..] = rows else { return Ok(Poll::Ready(false)); };
        let key = first.payload.key;
        if self.mutation_requires_reopen() { return Err(invalid()); }
        if rows.iter().enumerate().any(|(i, row)| self.device_guids.get(i) != Some(&row.member)
            || row.topology != self.placement_epoch || row.payload.key != key)
        { return Ok(Poll::Ready(false)); }
        match rows {
            [row] => {
                if !self.raw_receipt_key_eligible(IoClass::Data, key) { return Ok(Poll::Ready(false)); }
                if self.host_selector_busy() && (!self.has_complete_raw_canonical_roster(IoClass::Data, Self::canonical_root_key(), &[0])
                    || self.persisted_label_epoch != Some(self.placement_epoch) || self.label_lifecycle.is_some()
                    || !self.devices[0].is_online_direct_member())
                { return Ok(Poll::Ready(false)); }
                if let Some(selected) = self.hosted_volume_birth(key) { return Ok(Poll::Ready(selected == *row)); }
            }
            [left, right] => {
                if !self.has_hosted_mirror_volume_read_layout() || key == Self::canonical_root_key()
                    || crate::is_pool_placement_scan_internal_key(key)
                { return Ok(Poll::Ready(false)); }
                if let Some(selected) = self.hosted_mirror_births(key) { return Ok(Poll::Ready(selected == [*left, *right])); }
            }
            _ => return Ok(Poll::Ready(false)),
        }
        for (i, row) in rows.iter().copied().enumerate() {
            if self.retry_volume_birth(i, row)? == Poll::Ready(false) { return Ok(Poll::Ready(false)); }
        }
        Ok(Poll::Pending)
    }

    pub fn hosted_volume_birth_state(&self, birth: &RawProtectionIdentity,
        checksums: &[Option<[u8; 32]>; 2]) -> Result<std::task::Poll<bool>>
    {
        let rows = match birth {
            RawProtectionIdentity::Singleton(row) => std::slice::from_ref(row),
            RawProtectionIdentity::Mirror(rows) => &rows[..],
        };
        let state = self.volume_birth(rows)?;
        if state == std::task::Poll::Ready(true) && rows.iter().zip(checksums).enumerate().any(|(i, (row, expected))| {
            &self.devices[i].store().expected_read_checksum(row.payload.key).map(|sum| sum.0) != expected
        }) { return Err(invalid()); }
        Ok(state)
    }
}

impl ObservedMemberNode {
    pub fn hosted_birth_state(&self, pool: &Pool) -> Result<std::task::Poll<bool>> {
        let state = pool.volume_birth(std::slice::from_ref(&self.birth))?;
        if state == std::task::Poll::Ready(true) && !self.check_selected_checksum(pool) { return Err(invalid()); }
        Ok(state)
    }
}

impl ObservedMirrorMapNode {
    pub fn hosted_birth_state(&self, pool: &Pool) -> Result<std::task::Poll<bool>> {
        let state = pool.volume_birth(&self.births)?;
        if state == std::task::Poll::Ready(true) && !self.check_selected_checksum(pool) { return Err(invalid()); }
        Ok(state)
    }
}
