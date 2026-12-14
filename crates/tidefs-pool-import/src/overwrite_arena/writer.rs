// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One admitted arena writer reserves whole grains and publication credit.
//! A worker holds only the positioned operation and exact import custody.

mod edit;
mod read;
pub use read::{ReadAdmission, ReadBuffer, ReadCompletion, ReadReply, ReadView, ReadWork};
pub(super) mod selection;
#[cfg(target_os = "linux")]
mod remote;
#[cfg(target_os = "linux")]
pub use remote::{Dispatch, HostOutcome, PendingPlacement};
#[cfg(target_os = "linux")]
pub use read::PendingRead;
pub use selection::{Publication, Published};

use super::{refusal, AdmittedMember, Birth, Locator, MappingKey, RecoveredState, Result};
use std::{collections::BTreeSet, fs::File, io, sync::{Arc, atomic::{AtomicBool, Ordering}}};
use tidefs_canonical_frame::overwrite_arena::{Choice, ARENA_SLOTS, GRAIN_BYTES};
#[cfg(target_os = "linux")]
use tidefs_canonical_frame::overwrite_arena::Identity;
#[cfg(test)]
use std::os::unix::fs::FileExt;

const OVERWRITE_PAGES: usize = 5 * edit::POINT_PAGES + 1;
const FOLD_PAGES: usize = 2 * edit::POINT_PAGES;
const WRITE_PAGES: usize = OVERWRITE_PAGES + FOLD_PAGES;
const CONTROL_FLOOR: usize = 20;
const RETIREMENT_LIMIT: usize = 128;
const OUTSTANDING: usize = 2;

/// Why the owner cannot charge a placement from its current selected view.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WritePressure {
    Pending,
    Metadata,
    Retirement,
}

/// The waiting request retains the same buffer until it receives a grant.
pub enum WriteAdmission {
    Ready(Placement),
    Wait(WritePressure, Box<[u8]>),
}

pub struct Writer {
    member: AdmittedMember,
    choice: Choice,
    state: RecoveredState,
    free: BTreeSet<u64>,
    owner: Arc<AtomicBool>,
    next_sequence: u64,
    pending: [Option<Reservation>; OUTSTANDING],
    reads: [Option<read::Pin>; read::READ_LIMIT],
    read_credits: read::ReadCredits,
    next_read: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Grant {
    mapping: MappingKey,
    predecessor: Locator,
    grain: u64,
    birth: Birth,
}

struct Reservation {
    grant: Grant,
    state: PlacementState,
}

enum PlacementState {
    Issued,
    Placed { digest: [u8; 32], visible_at: Option<i64> },
}

impl Reservation {
    fn locator(&self) -> Option<Locator> {
        let PlacementState::Placed { digest, .. } = self.state else { return None; };
        Some(Locator { grain: self.grant.grain, birth: self.grant.birth, digest })
    }

    fn visible_at(&self) -> Option<i64> {
        match self.state { PlacementState::Placed { visible_at, .. } => visible_at, _ => None }
    }
}

/// Move this into the host WRITE service. Neither this request nor its
/// completion can allocate a new range or publish a root.
#[must_use = "run or cancel this placement and return its terminal completion"]
pub struct Placement {
    #[cfg(any(test, target_os = "linux"))]
    member: File,
    custody: File,
    owner: Arc<AtomicBool>,
    grant: Grant,
    #[cfg(target_os = "linux")]
    identity: Identity,
    #[cfg(test)]
    offset: u64,
    #[cfg(any(test, target_os = "linux"))]
    input: Box<[u8]>,
}

#[must_use = "the Pool owner must collect this terminal completion"]
pub struct Completion {
    _custody: File,
    owner: Arc<AtomicBool>,
    grant: Grant,
    outcome: io::Result<Option<[u8; 32]>>,
}

impl Placement {
    #[cfg(test)]
    pub(in crate::overwrite_arena) fn run(self) -> Completion {
        let written = self.member.write_all_at(&self.input, self.offset)
            .map(|()| Some(*blake3::hash(&self.input).as_bytes()));
        self.complete(written)
    }

    pub fn cancel(self) -> Completion {
        self.complete(Ok(None))
    }

    fn complete(self, outcome: io::Result<Option<[u8; 32]>>) -> Completion {
        Completion { _custody: self.custody, owner: self.owner, grant: self.grant, outcome }
    }
}

impl Writer {
    /// Enter a new epoch on an already admitted descriptor. In case of
    /// failure the caller still owns the claim and must tear down admission.
    pub fn start(member: &mut Option<AdmittedMember>, key: &[u8; 32]) -> Result<Self> {
        let admitted = member.as_mut().ok_or_else(|| refusal("no arena import claim"))?;
        let epoch = admitted.begin_writable_epoch(key)?;
        let free = (0..admitted.geometry().grains())
            .filter(|grain| !epoch.state.ranges.contains_key(grain)).collect();
        Ok(Self {
            member: member.take().expect("writable epoch has its import claim"),
            choice: epoch.choice, state: epoch.state, free, owner: Arc::new(AtomicBool::new(false)),
            next_sequence: 1, pending: [None, None],
            reads: [None; read::READ_LIMIT], read_credits: Arc::default(), next_read: 1,
        })
    }

    pub fn state(&self) -> &RecoveredState { &self.state }

    pub fn has_free_grain(&self) -> bool { !self.free.is_empty() }

    fn check_transport(&self) -> Result<()> {
        if self.owner.load(Ordering::Acquire) {
            return Err(refusal("arena host outcome uncertain; reopen under a new import claim"));
        }
        Ok(())
    }

    pub fn publication_in_flight(&self) -> bool { self.member.publisher.is_none() }

    fn publisher_head(&self) -> Result<tidefs_canonical_frame::overwrite_arena::VerifiedChoice> {
        self.member.publisher.as_ref().ok_or_else(|| refusal("arena publication already in flight"))?.head()
            .map_err(|error| refusal(format!("arena publication fenced: {error:?}")))
    }

    // During one publication the last collected view still authorizes a
    // disjoint read or placement; its live and retired space stays charged.
    fn check_selected_view(&self) -> Result<()> {
        self.check_transport()?;
        if !self.publication_in_flight() { self.publisher_head()?; }
        Ok(())
    }

    /// Accept only a supported edit with one grain, one completion slot,
    /// a retirement row, and worst-case COW pages, excluding control floors.
    pub fn reserve(&mut self, mapping: MappingKey, input: Box<[u8]>) -> Result<Option<Placement>> {
        Ok(match self.admit_write(mapping, input)? {
            WriteAdmission::Ready(work) => Some(work),
            WriteAdmission::Wait(_, _) => None,
        })
    }

    pub fn admit_write(&mut self, mapping: MappingKey, input: Box<[u8]>) -> Result<WriteAdmission> {
        self.check_selected_view()?;
        if input.len() as u64 != GRAIN_BYTES {
            return Err(refusal("arena overwrite requires one full grain"));
        }
        let predecessor = *self.state.live.mappings.get(&mapping)
            .ok_or_else(|| refusal("arena overwrite requires an allocated file grain"))?;
        use WritePressure::{Metadata, Pending, Retirement};
        let Some(index) = self.pending.iter().position(Option::is_none) else { return Ok(WriteAdmission::Wait(Pending, input)); };
        let pending = self.pending.iter().flatten();
        if pending.clone().any(|entry| entry.grant.mapping.0 == mapping.0) {
            return Ok(WriteAdmission::Wait(Pending, input));
        }
        let reserved = pending.count();
        if ARENA_SLOTS as usize - self.state.pages.len() < (reserved + 1) * WRITE_PAGES + CONTROL_FLOOR {
            return Ok(WriteAdmission::Wait(Metadata, input));
        }
        if self.state.retired.len() + reserved >= RETIREMENT_LIMIT {
            return Ok(WriteAdmission::Wait(Retirement, input));
        }
        let Some(&grain) = self.free.first() else { return Ok(WriteAdmission::Wait(Retirement, input)); };
        if self.state.ranges.contains_key(&grain) {
            return Err(refusal("arena free-space summary disagrees with the selected range map"));
        }
        #[cfg(test)]
        let offset = self.member.geometry().data_offset(grain).expect("bounded free grain");
        let custody = self.member.retain_member_io()?;
        #[cfg(any(test, target_os = "linux"))]
        let member = self.member.member().try_clone().map_err(|error| refusal(format!("retain arena member: {error}")))?;
        let birth = (self.choice.root.epoch, self.next_sequence);
        self.next_sequence = self.next_sequence.checked_add(1).ok_or_else(|| refusal("arena birth sequence exhausted"))?;
        let grant = Grant { mapping, predecessor, grain, birth };
        self.free.remove(&grain);
        self.pending[index] = Some(Reservation { grant, state: PlacementState::Issued });
        Ok(WriteAdmission::Ready(Placement { custody, owner: Arc::clone(&self.owner), grant,
            #[cfg(any(test, target_os = "linux"))] member,
            #[cfg(target_os = "linux")] identity: self.member.identity(),
            #[cfg(test)] offset,
            #[cfg(any(test, target_os = "linux"))] input, }))
    }

    /// Collect exactly one issued operation. Successful transfer is still
    /// unselected and unsealed; `fsync` must publish before acknowledging it.
    pub fn collect(&mut self, completion: Completion) -> Result<Option<Locator>> {
        if !Arc::ptr_eq(&completion.owner, &self.owner) {
            return Err(refusal("arena completion belongs to another import owner"));
        }
        let entry = self.pending.iter_mut().find(|entry| entry.as_ref().is_some_and(|entry|
            entry.grant == completion.grant && matches!(entry.state, PlacementState::Issued)))
            .ok_or_else(|| refusal("arena completion does not match an issued placement"))?;
        let grant = completion.grant;
        if let Ok(Some(digest)) = completion.outcome {
            entry.as_mut().expect("issued placement").state = PlacementState::Placed { digest, visible_at: None };
            return Ok(Some(Locator { grain: grant.grain, birth: grant.birth, digest }));
        }
        // A cancelled or failed positioned operation is terminal. Its
        // destination was free in every selected view and remains invisible.
        *entry = None;
        self.free.insert(grant.grain);
        completion.outcome.map(|_| None).map_err(|error| refusal(format!("place arena grain: {error}")))
    }

    /// Admit ordinary live visibility without releasing the original
    /// reservation or changing any selected allocation or inode record.
    pub fn accept_placement(&mut self, mapping: MappingKey, locator: Locator, changed_ns: i64) -> Result<()> {
        self.check_selected_view()?;
        let entry = self.pending.iter_mut().flatten().find(|entry|
            entry.grant.mapping == mapping && entry.locator() == Some(locator))
            .ok_or_else(|| refusal("arena live write does not match a completed placement"))?;
        let PlacementState::Placed { visible_at, .. } = &mut entry.state else { unreachable!("matched placed locator"); };
        if visible_at.is_some() { return Err(refusal("arena placement already visible")); }
        *visible_at = Some(changed_ns);
        Ok(())
    }

    pub fn live_write_time(&self, inode: tidefs_canonical_frame::overwrite_arena::view::InodeKey) -> Option<i64> {
        self.pending.iter().flatten().find(|entry| entry.grant.mapping.0 == inode)?.visible_at()
    }

    pub fn has_live_placements(&self) -> bool {
        self.pending.iter().flatten().any(|entry| entry.visible_at().is_some())
    }

    /// Abandon a completed but unpublished edit. Issued work retains its
    /// claim until terminal collection, even if its caller already left.
    pub fn discard(&mut self, mapping: MappingKey, placed: Locator) -> Result<()> {
        if self.publication_in_flight() { return Err(refusal("cannot discard during arena publication")); }
        let entry = self.pending.iter_mut().find(|entry| entry.as_ref().is_some_and(|entry|
            entry.grant.mapping == mapping && entry.locator() == Some(placed) && entry.visible_at().is_none()))
            .ok_or_else(|| refusal("arena discard does not match a completed placement"))?;
        *entry = None;
        self.free.insert(placed.grain);
        Ok(())
    }

    pub fn export(self) -> Result<()> { self.member.export() }
}
