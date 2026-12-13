// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Positioned I/O for the overwrite arena's fixed selector copies. The
//! Pool owner supplies the exact admitted member and holds exclusive import
//! custody through writable recovery and publication. This does not open a
//! path, acquire write authority, or permit the old Store to read this layout.

use std::{fs::File, io, os::unix::fs::FileExt};
use tidefs_canonical_frame::{
    overwrite_arena::{self as wire, Choice, ChoiceError, Identity, Selection, VerifiedChoice, SELECTOR_OFFSETS},
    FRAME_BYTES,
};

const WITNESS: usize = 2;

#[derive(Debug)]
pub enum Error {
    Device(io::Error),
    Wire(ChoiceError),
    ExactChoiceChanged,
    UnverifiedClosure,
    Fenced,
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self { Self::Device(error) }
}

impl From<ChoiceError> for Error {
    fn from(error: ChoiceError) -> Self { Self::Wire(error) }
}

type Result<T> = std::result::Result<T, Error>;
type Copies = [Option<VerifiedChoice>; 3];

pub struct Selector<'a> {
    member: &'a File,
    key: &'a [u8; 32],
    identity: Identity,
}

impl<'a> Selector<'a> {
    pub fn new(member: &'a File, key: &'a [u8; 32], identity: Identity) -> Self {
        Self { member, key, identity }
    }

    fn read_copy(&self, slot: usize) -> Result<Option<VerifiedChoice>> {
        let mut frame = [0; FRAME_BYTES];
        self.member.read_exact_at(&mut frame, SELECTOR_OFFSETS[slot])?;
        Ok(Choice::decode(self.key, self.identity, &frame)?)
    }

    fn read_copies(&self) -> Result<Copies> {
        Ok([self.read_copy(0)?, self.read_copy(1)?, self.read_copy(WITNESS)?])
    }

    fn require_copy(&self, slot: usize, expect: VerifiedChoice) -> Result<()> {
        if self.read_copy(slot)? != Some(expect) { return Err(Error::ExactChoiceChanged); }
        Ok(())
    }

    fn require_converged(&self, expect: VerifiedChoice) -> Result<()> {
        for slot in 0..SELECTOR_OFFSETS.len() { self.require_copy(slot, expect)?; }
        Ok(())
    }

    /// Selects before verifying the closure. An invalid winner fails; the
    /// caller never receives a candidate list to try until one succeeds.
    pub fn recover(&self, verify_closure: impl FnOnce(Choice) -> Result<()>) -> Result<Selection> {
        let winner = wire::select(self.read_copies()?)?;
        verify_closure(winner.winner.choice())?;
        Ok(winner)
    }

    /// Called only under exclusive import custody, with old providers
    /// fenced. Allocation remains disabled until this repair and the next
    /// selected epoch handoff. No losing root is followed during repair.
    pub fn repair(self, verify_closure: impl FnOnce(Choice) -> Result<()>) -> Result<Publisher<'a>> {
        let copies = self.read_copies()?;
        let selected = wire::select(copies)?;
        verify_closure(selected.winner.choice())?;
        if self.read_copies()? != copies { return Err(Error::ExactChoiceChanged); }
        if selected.repair_mask != 0 {
            let mut frame = [0; FRAME_BYTES];
            selected.winner.choice().encode(self.key, self.identity, &mut frame)?;
            for (slot, &offset) in SELECTOR_OFFSETS.iter().enumerate() {
                if selected.repair_mask & (1 << slot) != 0 {
                    self.member.write_all_at(&frame, offset)?;
                }
            }
            self.member.sync_data()?;
        }
        self.require_converged(selected.winner)?;
        Ok(Publisher { selector: self, head: selected.winner, fenced: false })
    }
}

/// The Pool owner retains this for the lifetime of one exclusive admission.
/// No allocation or epoch ticket is granted by the selector itself.
pub struct Publisher<'a> {
    selector: Selector<'a>,
    head: VerifiedChoice,
    fenced: bool,
}

impl Publisher<'_> {
    pub fn head(&self) -> Result<VerifiedChoice> {
        if self.fenced { return Err(Error::Fenced); }
        Ok(self.head)
    }

    /// Seal staged immutable pages with the witness, verify the closure,
    /// then issue the two normal copies and confirm their common choice.
    /// An error after entry into the persistent transition fences this
    /// publisher. The owner must retain both closures and recover afresh.
    pub fn publish(&mut self, next: Choice, verify_prepared: impl FnOnce(Choice) -> Result<()>) -> Result<()> {
        let old = self.head()?;
        let member = self.selector.member;
        let mut frame = [0; FRAME_BYTES];
        let candidate = next.encode(self.selector.key, self.selector.identity, &mut frame)?;
        if !candidate.immediately_follows(old) { return Err(Error::ExactChoiceChanged); }
        self.fenced = true;
        self.selector.require_converged(old)?;
        member.write_all_at(&frame, SELECTOR_OFFSETS[WITNESS])?;
        member.sync_data()?;
        self.selector.require_copy(WITNESS, candidate)?;
        verify_prepared(next)?;
        self.selector.require_copy(0, old)?;
        self.selector.require_copy(1, old)?;
        let first = (next.generation & 1) as usize;
        member.write_all_at(&frame, SELECTOR_OFFSETS[first])?;
        member.write_all_at(&frame, SELECTOR_OFFSETS[first ^ 1])?;
        member.sync_data()?;
        self.selector.require_converged(candidate)?;
        self.head = candidate;
        self.fenced = false;
        Ok(())
    }
}
