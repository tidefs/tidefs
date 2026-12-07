// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Retained descriptor rules shared by file and kernel I/O adapters. Inputs
//! must be fully decoded for the correct member, layout, and physical slot.
//! No result here authorizes exposure before the retained graphs are checked.
use super::wire::FrameRef;
use core::num::NonZeroU64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Slot<R> {
    Blank,
    Damaged,
    Valid(R),
}

/// The physical ordering of a rotation is always older primary, newer backup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetainedPair<R> {
    Unused,
    Single(R),
    Mirror(R),
    Rotation(R, R),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PairError {
    NoWitness,
    Conflict,
}

pub fn retain_pair<R: Eq>(
    primary: Slot<R>,
    backup: Slot<R>,
    generation: impl Fn(&R) -> NonZeroU64,
) -> Result<RetainedPair<R>, PairError> {
    include!("retain_pair.inc")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChainError {
    Unpublished,
    Ambiguous,
    Broken(NonZeroU64, NonZeroU64),
    BelowFloor,
}

/// `records` is the complete union of admitted pair candidates sorted by
/// generation. A caller must not omit records to meet a digest or floor.
pub fn select_chain<R>(
    records: &[R],
    minimum: u64,
    generation: impl Fn(&R) -> NonZeroU64,
    linked: impl Fn(&R, &R) -> bool,
) -> Result<&R, ChainError> {
    include!("retained_chain.inc")
}

/// The three fixed roles must pair in catalog, allocator, lifecycle order.
/// Compare logical identity, not offset or allocation incarnation.
pub fn trees_follow(old: [FrameRef; 3], new: [FrameRef; 3], generation: NonZeroU64) -> bool {
    old.into_iter()
        .zip(new)
        .all(|(a, b)| include!("root_tree_follows.inc"))
}

pub fn linked(
    previous: NonZeroU64,
    current: NonZeroU64,
    digest: &[u8; 32],
    parent: &[u8; 32],
    trees_follow: impl FnOnce() -> bool,
) -> bool {
    include!("root_link.inc")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_pairs_and_reversed_rotation_fail_closed() {
        let a = NonZeroU64::MIN;
        let b = a.checked_add(2).unwrap();
        let pair = |p, q| retain_pair(p, q, |r| *r);
        assert_eq!(pair(Slot::Blank, Slot::Damaged), Err(PairError::NoWitness));
        assert_eq!(
            pair(Slot::Valid(a), Slot::Valid(a)),
            Ok(RetainedPair::Mirror(a))
        );
        assert_eq!(
            pair(Slot::Valid(a), Slot::Valid(b)),
            Ok(RetainedPair::Rotation(a, b))
        );
        assert_eq!(
            pair(Slot::Valid(b), Slot::Valid(a)),
            Err(PairError::Conflict)
        );
    }

    #[test]
    fn select_checks_every_link_before_consulting_the_floor() {
        let a = NonZeroU64::MIN;
        let b = a.checked_add(1).unwrap();
        let c = b.checked_add(1).unwrap();
        let gens = [a, b, c];
        assert_eq!(
            select_chain(&gens, 4, |g| *g, |x, y| x.checked_add(1) == Some(*y)),
            Err(ChainError::BelowFloor)
        );
        assert_eq!(
            select_chain(&gens, 4, |g| *g, |x, _| *x == b),
            Err(ChainError::Broken(a, b))
        );
        assert_eq!(
            select_chain(&gens, 3, |g| *g, |x, y| x.checked_add(1) == Some(*y)),
            Ok(&c)
        );
    }
}
