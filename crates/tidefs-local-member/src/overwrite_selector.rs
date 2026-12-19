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

/// Experiment-only timestamps. Output is buffered by the QA guest in RAM.
#[doc(hidden)]
pub fn trace_arena(label: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("TIDEFS_ARENA_QA_PHASES").is_some()) { return; }
    use rustix::time::{clock_gettime, ClockId};
    let time = clock_gettime(ClockId::Monotonic);
    eprintln!("ARENA-PHASE {} {label}", time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64);
}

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
    pub fn repair(self, verify_closure: impl FnOnce(Choice) -> Result<()>) -> Result<Publisher> {
        let copies = self.read_copies()?;
        let selected = wire::select(copies)?;
        verify_closure(selected.winner.choice())?;
        if self.read_copies()? != copies { return Err(Error::ExactChoiceChanged); }
        let member = self.member.try_clone()?;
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
        Ok(Publisher { member, key: *self.key, identity: self.identity, head: selected.winner, fenced: false })
    }
}

/// The Pool owner retains this for the lifetime of one exclusive admission.
/// No allocation or epoch ticket is granted by the selector itself.
pub struct Publisher {
    member: File,
    key: [u8; 32],
    identity: Identity,
    head: VerifiedChoice,
    fenced: bool,
}

impl Publisher {
    pub fn head(&self) -> Result<VerifiedChoice> {
        if self.fenced { return Err(Error::Fenced); }
        Ok(self.head)
    }

    /// Seal staged immutable pages with the witness, verify the closure,
    /// then issue the two normal copies and confirm their common choice.
    /// An error after entry into the persistent transition fences this
    /// publisher. The owner must retain both closures and recover afresh.
    pub fn publish(&mut self, next: Choice, verify_prepared: impl FnOnce(Choice) -> Result<()>) -> Result<()> {
        trace_arena("selector-enter");
        let old = self.head()?;
        let member = &self.member;
        let selector = Selector::new(member, &self.key, self.identity);
        let mut frame = [0; FRAME_BYTES];
        let candidate = next.encode(&self.key, self.identity, &mut frame)?;
        if !candidate.immediately_follows(old) { return Err(Error::ExactChoiceChanged); }
        self.fenced = true;
        selector.require_converged(old)?;
        trace_arena("witness-write");
        member.write_all_at(&frame, SELECTOR_OFFSETS[WITNESS])?;
        trace_arena("witness-flush");
        member.sync_data()?;
        trace_arena("witness-sealed");
        selector.require_copy(WITNESS, candidate)?;
        trace_arena("closure-verify");
        verify_prepared(next)?;
        trace_arena("closure-verified");
        selector.require_copy(0, old)?;
        selector.require_copy(1, old)?;
        selector.require_copy(WITNESS, candidate)?;
        trace_arena("normal-write");
        let first = (next.generation & 1) as usize;
        member.write_all_at(&frame, SELECTOR_OFFSETS[first])?;
        member.write_all_at(&frame, SELECTOR_OFFSETS[first ^ 1])?;
        trace_arena("normal-flush");
        member.sync_data()?;
        trace_arena("normal-sealed");
        selector.require_converged(candidate)?;
        self.head = candidate;
        self.fenced = false;
        trace_arena("selector-exit");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_canonical_frame::overwrite_arena::ArenaRef;

    const ID: Identity = Identity { pool: [1; 16], member: [2; 16] };
    const KEY: [u8; 32] = [3; 32];

    fn write_copy(member: &File, slot: usize, choice: Choice) -> VerifiedChoice {
        let mut frame = [0; FRAME_BYTES];
        let token = choice.encode(&KEY, ID, &mut frame).unwrap();
        member.write_all_at(&frame, SELECTOR_OFFSETS[slot]).unwrap();
        token
    }

    fn fresh() -> (File, VerifiedChoice, Choice) {
        let member = tempfile::tempfile().unwrap();
        member.set_len(SELECTOR_OFFSETS[WITNESS] + FRAME_BYTES as u64).unwrap();
        let first = Choice {
            generation: 1,
            root: ArenaRef { slot: 1, epoch: 1, sequence: 7, digest: [4; 32] },
            predecessor: [0; 32],
        };
        let old = write_copy(&member, 0, first);
        write_copy(&member, 1, first);
        write_copy(&member, WITNESS, first);
        member.sync_data().unwrap();
        let next = Choice {
            generation: 2,
            root: ArenaRef { slot: 2, epoch: 2, sequence: 0, digest: [5; 32] },
            predecessor: old.tag(),
        };
        (member, old, next)
    }

    #[test]
    fn witness_prepares_but_does_not_override_normals() {
        let (member, old, next) = fresh();
        write_copy(&member, WITNESS, next);
        member.sync_data().unwrap();
        let selector = Selector::new(&member, &KEY, ID);
        let selected = selector.recover(|choice| {
            assert_eq!(choice, old.choice());
            Ok(())
        }).unwrap();
        assert_eq!(selected.repair_mask, 1 << WITNESS);
        let mut owner = selector.repair(|_| Ok(())).unwrap();
        owner.publish(next, |choice| { assert_eq!(choice, next); Ok(()) }).unwrap();
        let selected = Selector::new(&member, &KEY, ID).recover(|_| Ok(())).unwrap();
        assert_eq!(selected.repair_mask, 0);
        assert_eq!(selected.winner.choice(), next);
    }

    #[test]
    fn selected_bad_root_does_not_try_the_other_copy() {
        let (member, _, next) = fresh();
        write_copy(&member, WITNESS, next);
        write_copy(&member, 0, next);
        member.sync_data().unwrap();
        let selector = Selector::new(&member, &KEY, ID);
        let result = selector.recover(|choice| {
            assert_eq!(choice, next);
            Err(Error::UnverifiedClosure)
        });
        assert!(matches!(result, Err(Error::UnverifiedClosure)));
        assert_eq!(selector.read_copies().unwrap().map(|copy| copy.unwrap().choice().generation), [2, 1, 2]);
    }

    #[test]
    fn failure_after_preparing_the_witness_fences_live_publication() {
        let (member, old, next) = fresh();
        let mut owner = Selector::new(&member, &KEY, ID).repair(|_| Ok(())).unwrap();
        assert!(matches!(owner.publish(next, |_| Err(Error::UnverifiedClosure)), Err(Error::UnverifiedClosure)));
        assert!(matches!(owner.publish(next, |_| Ok(())), Err(Error::Fenced)));
        let reopened = Selector::new(&member, &KEY, ID).recover(|_| Ok(())).unwrap();
        assert_eq!(reopened.winner, old);
        assert_eq!(reopened.repair_mask, 1 << WITNESS);
    }
}
