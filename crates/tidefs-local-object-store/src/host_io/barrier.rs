// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One ordered barrier, never a transaction or an authority token. All bytes
//! and exact positions come from the Pool's current transition. The service
//! cannot authorize a second sector, or make a failed first sector optional.
use super::{Image, Offer, Op, Pending, invalid};
use super::service::Work;
use crate::record_wire::RECORD_HEADER_LEN;
use rustix::fs::{fcntl_getfl, OFlags};
use std::io::{self, IoSlice};
use std::fs::File;
use std::os::unix::fs::FileExt;

// Two span copies, three canonical receipt copies. An inventory payload and
// its descriptor. Two predecessor copies to recheck after the prepared sync.
const BEFORE: usize = 5;
const WRITES: usize = 2;
const AFTER: usize = 2;
const COUNT: usize = BEFORE + WRITES + AFTER;
const ROW: usize = 12;
const HEADER: usize = COUNT * ROW;
const CHECKPOINT_PREPARE: u32 = 1 << 31;
const CHECKPOINT_SELECT: u32 = 1 << 30;
const CHECKPOINT_FLAGS: u32 = CHECKPOINT_PREPARE | CHECKPOINT_SELECT;
const SELECT_FULL: u32 = 1 << 29;
const DERIVATIVE_APPEND: u32 = 1 << 28;
// Previously invalid in both directions. Old peers reject this shape before
// mutation. No existing request changes its flush or refusal semantics.
const FULL_HANDOFF_V1: u32 = CHECKPOINT_FLAGS;
pub(super) const LIMIT: usize = 16 * 1024;

type Row<'a> = (u64, &'a [u8]);

pub(crate) struct Barrier(Image);

impl Barrier {
    pub(crate) fn new(before: &[Row<'_>], writes: &[Row<'_>], after: &[Row<'_>]) -> io::Result<Self> {
        Self::build(before, writes, after, 0)
    }

    /// Prepare writes the sealed image; a contiguous ordinary prefix needs
    /// no control write. Selection compares the exact prepared image before
    /// changing either live choice.
    pub(crate) fn prepare(before: &[Row<'_>], writes: &[Row<'_>], after: &[Row<'_>]) -> io::Result<Self> {
        Self::build(before, writes, after, CHECKPOINT_PREPARE)
    }

    pub(crate) fn select(before: &[Row<'_>], writes: &[Row<'_>], after: &[Row<'_>], full: bool) -> io::Result<Self> {
        Self::build(before, writes, after, CHECKPOINT_SELECT | if full { SELECT_FULL } else { 0 })
    }

    /// One final queue frame with its stop. No descriptor/selector writes,
    /// repair, refusal credit or substitute data-only barrier.
    pub(crate) fn full_handoff(choices: [u64; 3], selected: &[u8], pending: Row<'_>, at: u64, span: &[Row<'_>; 2]) -> io::Result<Self> {
        Self::build(&[(choices[0], selected), (choices[1], selected), (choices[2], selected),
            pending, (at, &[0; RECORD_HEADER_LEN])], &[], span, FULL_HANDOFF_V1)
    }

    /// One actual append with no selector writes. The first carries the
    /// marker; its separately posted mate needs full sync.
    pub(crate) fn derivative(choices: [u64; 3], selected: &[u8], at: u64,
        span: &[Row<'_>; 2], full: bool) -> io::Result<Self> {
        Self::build(&[(choices[0], selected), (choices[1], selected), (choices[2], selected),
            (at, &[0; RECORD_HEADER_LEN])], &[], span,
            CHECKPOINT_PREPARE | DERIVATIVE_APPEND | if full { SELECT_FULL } else { 0 })
    }

    fn build(before: &[Row<'_>], writes: &[Row<'_>], after: &[Row<'_>], mode: u32) -> io::Result<Self> {
        if before.len() > BEFORE || writes.len() > WRITES || after.len() > AFTER
            || writes.is_empty() && !matches!(mode & CHECKPOINT_FLAGS, CHECKPOINT_PREPARE | FULL_HANDOFF_V1)
        {
            return Err(invalid("barrier exceeds ordered write bound"));
        }
        let mut layout = [0; HEADER];
        let mut total = HEADER;
        let mut parts = [IoSlice::new(&[]); COUNT + 1];
        let mut next = 1;
        for (start, rows) in [(0, before), (BEFORE, writes), (BEFORE + WRITES, after)] {
            for (index, &(offset, bytes)) in rows.iter().enumerate() {
                if bytes.is_empty() || bytes.len() > LIMIT - total || offset > i64::MAX as u64 - bytes.len() as u64 {
                    return Err(invalid("invalid barrier span"));
                }
                total += bytes.len();
                let pos = ROW * (start + index);
                layout[pos..pos + 8].copy_from_slice(&offset.to_le_bytes());
                layout[pos + 8..pos + ROW].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                parts[next] = IoSlice::new(bytes);
                next += 1;
            }
        }
        // The flag describes the operation even if the first write row is
        // empty. Its byte length still decodes as zero, with address zero.
        let length = writes.first().map_or(0, |row| row.1.len() as u32);
        layout[BEFORE * ROW + 8..(BEFORE + 1) * ROW]
            .copy_from_slice(&(length | mode).to_le_bytes());
        parts[0] = IoSlice::new(&layout);
        Image::from_slices(&parts[..next]).map(Self)
    }

    pub(crate) fn post(self, offer: Offer, file: &File, body: Option<(u64, Image)>) -> io::Result<Pending> {
        self.post_witness(offer, file, body.as_ref().map(|(offset, image)| (*offset, image)))
    }

    pub(crate) fn post_witness(self, offer: Offer, file: &File, body: Option<(u64, &Image)>) -> io::Result<Pending> {
        let range = body.map_or((0, 0), |(offset, image)| (offset, image.len()));
        offer.post(Op::Sync, Some(file), [(0, self.0.len()), range], Some(self.0), None,
            body.map(|(_, image)| image.file()))
    }
}

fn write(file: &File, bytes: &[u8], offset: u64, work: &mut Work) -> io::Result<usize> {
    work.attempt(bytes.len());
    file.write_at(bytes, offset)
}

fn sync(file: &File, full: bool, work: &mut Work) -> io::Result<()> {
    work.barrier(full);
    if full { file.sync_all() } else { file.sync_data() }
}

fn compare(file: &File, (mut offset, expected): Row<'_>, work: &mut Work) -> io::Result<()> {
    // Compare the entire original sealed gather (including all frame tails)
    // without materializing another event-sized allocation or trusting a tag
    // derived only from the destination. Never repair a short read in place.
    let mut scratch = [0; 32 * 1024];
    for chunk in expected.chunks(scratch.len()) {
        let read = &mut scratch[..chunk.len()];
        work.attempt(chunk.len());
        if file.read_at(read, offset)? != chunk.len() || read != chunk {
            return Err(invalid("member differs from barrier witness"));
        }
        offset += chunk.len() as u64;
    }
    Ok(())
}

pub(super) fn execute(file: &File, limit: u64, plan: &Image, body: Option<Row<'_>>, refused: &mut bool,
    work: &mut Work) -> io::Result<()> {
    *refused = false;
    if !(HEADER..=LIMIT).contains(&plan.len()) { return Err(invalid("invalid seal length")); }
    let mut rows = [(0, &[][..]); COUNT];
    let mut next = HEADER;
    let mut mode = 0;
    let mut full = false;
    let mut derivative = false;
    for (index, (row, field)) in rows.iter_mut().zip(plan[..HEADER].chunks_exact(ROW)).enumerate() {
        let offset = u64::from_le_bytes(field[..8].try_into().unwrap());
        let encoded = u32::from_le_bytes(field[8..].try_into().unwrap());
        let len = if index == BEFORE {
            mode = encoded & CHECKPOINT_FLAGS;
            full = encoded & SELECT_FULL != 0;
            derivative = encoded & DERIVATIVE_APPEND != 0;
            if derivative && mode != CHECKPOINT_PREPARE || full && !derivative && mode != CHECKPOINT_SELECT {
                return Err(invalid("invalid sync mode"));
            }
            encoded & !(CHECKPOINT_FLAGS | SELECT_FULL | DERIVATIVE_APPEND)
        } else { encoded } as usize;
        if len > plan.len() - next || len == 0 && offset != 0
            || offset.checked_add(len as u64).is_none_or(|end| end > limit)
        {
            return Err(invalid("seal outside live member"));
        }
        *row = (offset, &plan[next..next + len]);
        next += len;
    }
    if next != plan.len() || rows[BEFORE].1.is_empty() && !matches!(mode, CHECKPOINT_PREPARE | FULL_HANDOFF_V1)
        || mode != 0 && body.is_none()
        || mode == CHECKPOINT_PREPARE && !rows[BEFORE + 1].1.is_empty()
        || mode == CHECKPOINT_SELECT && rows[BEFORE + 1].1.is_empty()
    { return Err(invalid("malformed seal")); }
    let (prior, remaining) = rows.split_at(BEFORE);
    let (writes, after) = remaining.split_at(WRITES);
    if derivative {
        let (at, bytes) = body.ok_or_else(|| invalid("missing derivative frame"))?;
        let zero = [0; RECORD_HEADER_LEN];
        let Some(frame) = bytes.strip_suffix(zero.as_slice()) else { return Err(invalid("missing derivative stop")); };
        if writes.iter().any(|row| !row.1.is_empty()) || !prior[4].1.is_empty()
            || prior[3] != (at, zero.as_slice()) || at.checked_add(bytes.len() as u64).is_none_or(|end| end > limit)
            || prior[..3].iter().any(|row| row.1 != prior[0].1) || after[0].1 != after[1].1
            || !crate::store::LocalObjectStore::host_derivative_frame_wire(
                [prior[0].0, prior[1].0, prior[2].0], prior[0].1.len(),
                [after[0].0, after[1].0], after[0].1.len(), at, frame, full,
            )
        { return Err(invalid("malformed derivative append")); }
        for &row in prior.iter().chain(after) { compare(file, row, work)?; }
        if write(file, bytes, at, work)? != bytes.len() { return Err(io::ErrorKind::WriteZero.into()); }
        compare(file, (at + frame.len() as u64, zero.as_slice()), work)?;
        sync(file, full, work)?;
        compare(file, (at, bytes), work)?;
        for &row in prior[..3].iter().chain(after) { compare(file, row, work)?; }
        return Ok(());
    }
    if mode == FULL_HANDOFF_V1 {
        let (at, bytes) = body.ok_or_else(|| invalid("missing handoff frame"))?;
        let (start, pending) = prior[3];
        let (stop, zero) = prior[4];
        if writes.iter().any(|row| !row.1.is_empty()) || pending.len() <= RECORD_HEADER_LEN
            || start.checked_add(pending.len() as u64) != Some(at) || stop != at
            || zero != [0; RECORD_HEADER_LEN] || bytes.len() != pending.len() + RECORD_HEADER_LEN
            || !bytes.ends_with(zero) || at.checked_add(bytes.len() as u64).is_none_or(|end| end > limit)
            || prior[..3].iter().any(|&(offset, choice)| choice.is_empty() || choice != prior[0].1
                || offset + choice.len() as u64 > start)
            || prior[..3].windows(2).any(|pair| pair[0].0 + pair[0].1.len() as u64 > pair[1].0)
            || after[0].1.is_empty() || after[0].1 != after[1].1
            || after[0].0 + after[0].1.len() as u64 > after[1].0
            || after[1].0 + after[1].1.len() as u64 > prior[0].0
            || !crate::store::LocalObjectStore::host_full_handoff_wire(
                [prior[0].0, prior[1].0, prior[2].0], prior[0].1.len(),
                [after[0].0, after[1].0], after[0].1.len(), start, pending, &bytes[..pending.len()],
            )
        { return Err(invalid("malformed full handoff")); }
        for &row in prior.iter().chain(after) { compare(file, row, work)?; }
        if write(file, bytes, at, work)? != bytes.len() { return Err(io::ErrorKind::WriteZero.into()); }
        compare(file, (at + pending.len() as u64, zero), work)?;
        sync(file, true, work)?;
        compare(file, (at, bytes), work)?;
        for &row in prior[..4].iter().chain(after) { compare(file, row, work)?; }
        return Ok(());
    }
    let prefix = mode == CHECKPOINT_PREPARE && writes.iter().all(|row| row.1.is_empty());
    let exact_refusal_shape = prefix && !prior[0].1.is_empty() && !prior[1].1.is_empty()
        && &prior[..2] == after && prior[2].1.len() == RECORD_HEADER_LEN
        && prior[3..].iter().all(|row| row.1.is_empty());
    let prepared_stop = if mode == CHECKPOINT_PREPARE {
        let (offset, bytes) = body.expect("checkpoint body");
        let (stop, zero) = prior.iter().copied().rev().find(|row| !row.1.is_empty())
            .ok_or_else(|| invalid("checkpoint prepare omitted its old stop"))?;
        if stop != offset || zero.iter().any(|&byte| byte != 0) || !bytes.ends_with(zero)
            || prefix && (zero.len() != RECORD_HEADER_LEN || bytes.len() <= zero.len())
        {
            return Err(invalid("checkpoint prepare lacks exact zero stops"));
        }
        Some((offset + (bytes.len() - zero.len()) as u64, zero))
    } else { None };
    for &witness in prior { compare(file, witness, work)?; }
    if mode == CHECKPOINT_SELECT { compare(file, body.expect("checkpoint body"), work)?; }
    for &(offset, bytes) in writes {
        if !bytes.is_empty() && write(file, bytes, offset, work)? != bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
    }
    if let Some(stop) = prepared_stop {
        let (offset, bytes) = body.expect("checkpoint body");
        match write(file, bytes, offset, work) {
            Ok(n) if n == bytes.len() => {}
            Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
            Err(error) => {
                // Only a negative result from the sole buffered regular-file
                // append can prove no bytes written. A short count, control
                // write, failed sync or failed readback cannot use this path.
                if exact_refusal_shape && error.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error())
                    && file.metadata().is_ok_and(|meta| meta.is_file())
                    && fcntl_getfl(file).is_ok_and(|flags| {
                        !flags.intersects(OFlags::DIRECT | OFlags::APPEND | OFlags::PATH | OFlags::SYNC | OFlags::DSYNC)
                    })
                {
                    for &witness in prior { compare(file, witness, work)?; }
                    *refused = true;
                }
                return Err(error);
            }
        }
        compare(file, stop, work)?;
    }
    sync(file, full, work)?;
    if let Some(expected) = body { compare(file, expected, work)?; }
    for &witness in writes.iter().chain(after) { compare(file, witness, work)?; }
    Ok(())
}
