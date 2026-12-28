// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A read projects only the uncovered part of a pinned predecessor. Both
//! inputs use the same coordinate system: file bytes or volume sectors.
use std::ops::Range;

/// The semantic owner supplies its visible edits in increasing start order,
/// including explicit zeroes and discards. Intersections with earlier edits,
/// or with either end of the read, do not produce duplicate gaps.
pub fn uncovered(range: Range<usize>, edits: impl Iterator<Item = Range<usize>> + Clone)
    -> impl Iterator<Item = Range<usize>> + Clone
{
    let mut at = range.start;
    let end = range.end;
    edits.take_while(move |edit| edit.start < end)
        .chain(std::iter::once(end..end))
        .filter_map(move |edit| {
            let gap = at..edit.start;
            at = at.max(edit.end);
            (!gap.is_empty()).then_some(gap)
        })
}
