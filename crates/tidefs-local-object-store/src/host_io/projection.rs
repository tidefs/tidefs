// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Delivery without a new member lookup. A retained input and its debit
//! stay together; a sparse reply is write-protected before issue. Neither
//! can need a second admission to release a terminal READ port.
use super::*;
use std::ops::Range;

pub(super) const MAX_ASSEMBLY: usize = 2 * MAX_IMAGE;

/// The producer can narrow this immutable view but cannot expose a
/// receipt, another record in the frame, or the rest of a cached file.
#[derive(Clone)]
pub struct ReadWindow<'a> {
    image: &'a Image,
    range: Range<usize>,
}

impl<'a> ReadWindow<'a> {
    pub fn entire(image: &'a Image) -> Self { Self { image, range: 0..image.len() } }

    pub fn restrict(self, range: Range<usize>) -> io::Result<Self> {
        if range.is_empty() || range.end > self.range.len() {
            return Err(invalid("projection outside verified content"));
        }
        let base = self.range.start;
        Ok(Self { image: self.image, range: base + range.start..base + range.end })
    }

    pub fn bytes(&self) -> &'a [u8] { &self.image[self.range.clone()] }
}

/// The same immutable extent for the lifetime of the loan. No new
/// lookup, member pin or storage decision may be made here.
pub trait ReadBacking: Send + Sync {
    fn window(&self) -> io::Result<ReadWindow<'_>>;
}

struct ReturnSpace {
    _slot: ReadResultSpace,
    _excess: Option<ReadScratch>,
}

/// The port is free. The registered import still accounts for the bytes.
pub struct ProjectedRead {
    image: Image,
    _space: ReturnSpace,
}

impl ProjectedRead {
    pub fn bytes(&self) -> &[u8] { &self.image }
}

/// No source is needed for an assembly. Its ordered pieces are captured
/// in the final output under write and shrink seals before the transfer.
#[must_use = "collect or drain a posted read; abandonment fences the import"]
pub struct ReadProjection<S> {
    pending: Option<Pending>,
    source: Option<S>,
    space: Option<ReturnSpace>,
}

impl HostIo {
    fn admit_projection(&self, len: usize) -> io::Result<Option<(Offer, ReturnSpace)>> {
        if self.lost() { return Err(invalid("lost READ registration")); }
        if !(1..=MAX_ASSEMBLY).contains(&len) { return Err(invalid("invalid read projection length")); }
        let Some(slot) = self.reserve_read_result() else { return Ok(None); };
        let excess = if len > MAX_IMAGE {
            let Some(extra) = self.reserve_read_scratch((len - MAX_IMAGE) as u64) else { return Ok(None); };
            Some(extra)
        } else { None };
        let Some(port) = self.reserve(Lane::Read)? else { return Ok(None); };
        Ok(Some((port, ReturnSpace { _slot: slot, _excess: excess })))
    }

    /// None means no rights were transferred. A provider failure after
    /// issue is never restartable as a miss, even for an all-zero range.
    pub fn project<S: ReadBacking>(&self, source: S) -> io::Result<Option<ReadProjection<S>>> {
        let window = source.window()?;
        let len = window.range.len();
        let Some((port, space)) = self.admit_projection(len)? else { return Ok(None); };
        let post = if len <= MAX_IMAGE {
            port.window(window.image, window.range.start, len)
        } else {
            port.assemble(len, [(0, window.bytes())])
        };
        ReadProjection::issued(post, Some(source), space)
    }

    pub fn project_pieces<'a, S: ReadBacking>(&self, len: usize,
        pieces: impl IntoIterator<Item = (usize, &'a [u8])>) -> io::Result<Option<ReadProjection<S>>>
    {
        let Some((port, space)) = self.admit_projection(len)? else { return Ok(None); };
        ReadProjection::issued(port.assemble(len, pieces), None, space)
    }

    /// Only a detached caller can wait. A busy port or debit never
    /// consumes the iterator. After a successful send drain that job only.
    pub fn read_pieces_until<'a>(&self, len: usize, deadline: Instant,
        pieces: impl IntoIterator<Item = (usize, &'a [u8])> + Clone) -> io::Result<ProjectedRead>
    {
        let mut job = loop {
            if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
            if let Some(job) = self.project_pieces::<std::convert::Infallible>(len, pieces.clone())? { break job; }
            self.wait_event(None, deadline)?;
        };
        loop {
            if let Some(image) = job.poll()? {
                if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
                return Ok(image);
            }
            if let Err(error) = self.wait_event(Some(job.readiness()), deadline) {
                job.expire();
                return Err(error);
            }
        }
    }
}

impl ReadBacking for std::convert::Infallible {
    fn window(&self) -> io::Result<ReadWindow<'_>> { match *self {} }
}

impl<S: ReadBacking> ReadProjection<S> {
    fn issued(result: io::Result<Pending>, source: Option<S>, space: ReturnSpace) -> io::Result<Option<Self>> {
        match result {
            Ok(pending) => Ok(Some(Self { pending: Some(pending), source, space: Some(space) })),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn readiness(&self) -> BorrowedFd<'_> { self.pending.as_ref().expect("posted read").readiness() }

    pub fn expire(mut self) { if let Some(mut pending) = self.pending.take() { drop(pending.poll()); } }

    pub fn poll(&mut self) -> io::Result<Option<ProjectedRead>> {
        let pending = self.pending.as_mut().ok_or_else(|| invalid("projection already consumed"))?;
        let Some(result) = pending.poll()? else { return Ok(None); };
        drop(self.pending.take());
        let Completion::Read(image) = result else { return Err(invalid("unexpected projection completion")); };
        if let Some(source) = self.source.take() {
            if source.window()?.bytes() != &image[..] { return Err(invalid("wrong immutable read projection")); }
        }
        let space = self.space.take().ok_or_else(|| invalid("projection already consumed"))?;
        Ok(Some(ProjectedRead { image, _space: space }))
    }
}
