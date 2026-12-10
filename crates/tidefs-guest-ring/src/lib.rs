// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous completion owner for a direct, single-region split ring.
//! All addresses are checked offsets within **one** authorized, fixed mapping.
#![forbid(unsafe_code)]
use std::{io, ops::Range, sync::atomic::Ordering};
use tidefs_guest_queue::{with_queue, Queue};
use vm_memory::{Bytes, MmapRegion, VolatileMemory, VolatileSlice};

/// Maximum payload bytes across all data descriptors of a direct request.
pub const MAX_DATA_BYTES: u32 = 128 * 1024;
/// Maximum number of data descriptors; the header and status are separate.
pub const MAX_DATA_SEGMENTS: u32 = 32;
type Result<T> = io::Result<T>;
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn extent(at: usize, len: usize, end: usize) -> Result<Range<usize>> {
    let hi = at
        .checked_add(len)
        .filter(|hi| *hi <= end)
        .ok_or_else(|| invalid("unmapped range"))?;
    Ok(at..hi)
}
fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    include!("extent-overlap.inc")
}
fn slice<'a>(m: &'a MmapRegion<()>, r: &Range<usize>) -> Result<VolatileSlice<'a>> {
    m.get_slice(r.start, r.len()).map_err(io::Error::other)
}
fn index(m: &MmapRegion<()>, off: usize) -> Result<u16> {
    Ok(u16::from_le(
        m.as_volatile_slice()
            .load(off, Ordering::Acquire)
            .map_err(io::Error::other)?,
    ))
}

/// All three tables are pinned together. No indirect descriptors or event indices.
#[derive(Clone, Copy)]
pub struct Layout {
    pub slots: u16,
    pub desc: usize,
    pub avail: usize,
    pub used: usize,
}
impl Layout {
    fn tables(&self, end: usize) -> Result<[Range<usize>; 3]> {
        let n = usize::from(self.slots);
        if !n.is_power_of_two()
            || n > 128
            || self.desc % 16 != 0
            || self.avail % 2 != 0
            || self.used % 4 != 0
        {
            return Err(invalid("ring layout"));
        }
        let tables = [
            extent(self.desc, 16 * n, end)?,
            extent(self.avail, 6 + 2 * n, end)?,
            extent(self.used, 6 + 8 * n, end)?,
        ];
        for (i, t) in tables.iter().enumerate() {
            if tables[..i].iter().any(|r| overlaps(r, t)) {
                return Err(invalid("overlapping tables"));
            }
        }
        Ok(tables)
    }
}
#[cfg(feature = "canonical-lookup")]
mod file_namespace;
#[cfg(feature = "canonical-lookup")]
pub use file_namespace::{FileNamespace, FilePublication};
#[cfg(feature = "canonical-lookup")]
mod lookup_reply;
#[cfg(feature = "canonical-lookup")]
pub use lookup_reply::{
    FileExport, FileGrants, FilePortExportConfig, FileQueueBases, FileQueueMemory, FileTurn,
    GuestOpenAbi, ReadOnlyFileExport,
};
#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
pub use lookup_reply::{FileQueueEvents, FileRamWindow, FileVringMessages};
#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
mod file_control;
#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
pub use file_control::{FileControlStream, FileSetupMessage};
#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
mod file_activation;
#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
mod file_handoff;
#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
pub use file_activation::{
    bind_file_peer, serve_authorized_edits_peer, serve_authorized_edits_peer_with_file_port,
    serve_authorized_file_peer, serve_authorized_link_peer, serve_authorized_rename_peer,
    serve_authorized_resize_peer, serve_authorized_unlink_peer, serve_authorized_write_peer,
    serve_with_access, BoundFilePeer, FileAccess, FileExportConfig,
};
#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
pub use file_handoff::receive_file_handoff;
mod forget;
pub use forget::ForgetBinding;
mod lookup;
pub use lookup::LookupSession;
mod direct;
pub use direct::{Reply, Request};

// Only the checked chain adapter can build this plan. No address-bearing public reply.
struct Response {
    payload: Vec<(usize, Vec<u8>)>,
    status_at: usize,
    status: u8,
}

trait Sink {
    fn payload(&mut self) -> Result<()>;
    fn status(&mut self) -> Result<()>;
    fn element(&mut self) -> Result<()>;
    fn release(&mut self) -> Result<()>;
}
fn publish(sink: &mut impl Sink) -> Result<()> {
    include!("completion.inc")
}
struct Stores<'a> {
    mem: &'a MmapRegion<()>,
    response: Response,
    used: usize,
    elem: usize,
    head: u16,
    next: u16,
    written: u32,
}
impl Sink for Stores<'_> {
    fn payload(&mut self) -> Result<()> {
        for (off, b) in &self.response.payload {
            self.mem
                .as_volatile_slice()
                .write_slice(b, *off)
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
    fn status(&mut self) -> Result<()> {
        self.mem
            .as_volatile_slice()
            .write_slice(&[self.response.status], self.response.status_at)
            .map_err(io::Error::other)
    }
    fn element(&mut self) -> Result<()> {
        let mut e = [0; 8];
        e[..4].copy_from_slice(&u32::from(self.head).to_le_bytes());
        e[4..].copy_from_slice(&self.written.to_le_bytes());
        self.mem
            .as_volatile_slice()
            .write_slice(&e, self.elem)
            .map_err(io::Error::other)
    }
    fn release(&mut self) -> Result<()> {
        self.mem
            .as_volatile_slice()
            .store(self.next.to_le(), self.used + 2, Ordering::Release)
            .map_err(io::Error::other)
    }
}
struct Bound {
    guest_base: u64,
    mem: MmapRegion<()>,
    tables: [Range<usize>; 3],
    layout: Layout,
    cursor: u16,
}
impl Bound {
    fn slot(&self) -> usize {
        usize::from(self.cursor % self.layout.slots)
    }
    fn head(&self) -> Result<Option<u16>> {
        let avail = self.layout.avail;
        let pending = index(&self.mem, avail + 2)?.wrapping_sub(self.cursor);
        if pending == 0 {
            return Ok(None);
        }
        if pending > self.layout.slots {
            return Err(invalid("too many available entries"));
        }
        let mut h = [0; 2];
        self.mem
            .as_volatile_slice()
            .read_slice(&mut h, avail + 4 + 2 * self.slot())
            .map_err(io::Error::other)?;
        let head = u16::from_le_bytes(h);
        if head >= self.layout.slots {
            return Err(invalid("descriptor head exceeds queue"));
        }
        Ok(Some(head))
    }
    fn stores(&self, head: u16, r: Response) -> Result<Stores<'_>> {
        if r.payload.len() > 32 {
            return Err(invalid("response segment count"));
        }
        let mut occupied = self.tables.to_vec();
        let mut total = 1usize;
        for (off, len) in std::iter::once((r.status_at, 1))
            .chain(r.payload.iter().map(|(off, b)| (*off, b.len())))
        {
            let dest = extent(off, len, self.mem.size())?;
            if len == 0 || occupied.iter().any(|old| overlaps(old, &dest)) {
                return Err(invalid("response overlaps ring or another output"));
            }
            occupied.push(dest);
        }
        for (_, b) in &r.payload {
            total = total
                .checked_add(b.len())
                .filter(|n| *n <= 128 * 1024 + 1)
                .ok_or_else(|| invalid("response too large"))?;
        }
        Ok(Stores {
            mem: &self.mem,
            response: r,
            used: self.layout.used,
            elem: self.layout.used + 4 + 8 * self.slot(),
            head,
            next: self.cursor.wrapping_add(1),
            written: total as u32,
        })
    }
}
struct UsedElement<'a> {
    b: &'a Bound,
    head: u16,
}
impl UsedElement<'_> {
    fn element(&self, written: u32) -> Result<()> {
        let mut elem = [0; 8];
        elem[..4].copy_from_slice(&u32::from(self.head).to_le_bytes());
        elem[4..].copy_from_slice(&written.to_le_bytes());
        self.b
            .mem
            .as_volatile_slice()
            .write_slice(&elem, self.b.layout.used + 4 + 8 * self.b.slot())
            .map_err(io::Error::other)
    }
    fn release(&self) -> Result<()> {
        self.b
            .mem
            .as_volatile_slice()
            .store(
                self.b.cursor.wrapping_add(1).to_le(),
                self.b.layout.used + 2,
                Ordering::Release,
            )
            .map_err(io::Error::other)
    }
}

/// Dropping ends this local mapping; it never sends a protocol acknowledgement.
pub struct Binding<'q> {
    queue: Queue<'q>,
    bound: Option<Bound>,
    fenced: bool,
}
/// `map` must be a fixed, authorized shared RAM region, never resized or
/// reassigned by the VMM while this synchronous owner exists.
pub fn with_mapping<R>(
    map: MmapRegion<()>,
    layout: Layout,
    guest_base: u64,
    base: u16,
    run: impl for<'q> FnOnce(Binding<'q>) -> R,
) -> Result<R> {
    guest_base
        .checked_add(map.size() as u64)
        .ok_or_else(|| invalid("guest memory extent wraps"))?;
    let tables = layout.tables(map.size())?;
    if index(&map, layout.used + 2)? != base {
        return Err(invalid("cannot resume inflight requests"));
    }
    with_bound(
        Bound {
            guest_base,
            mem: map,
            tables,
            layout,
            cursor: base,
        },
        run,
    )
}
// Geometry and the resume index must have been checked before moving the map.
fn with_bound<R>(bound: Bound, run: impl for<'q> FnOnce(Binding<'q>) -> R) -> Result<R> {
    with_queue(bound.layout.slots, |mut queue| {
        if !queue.bind() {
            return Err(invalid("cannot bind queue"));
        }
        Ok(run(Binding {
            queue,
            bound: Some(bound),
            fenced: false,
        }))
    })
}
// Keep the latch armed on Err or unwind. Only the checked program reopens it.
fn guarded<T>(fenced: &mut bool, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let closed = || invalid("binding is fenced");
    include!("guard.inc")
}
impl Binding<'_> {
    /// No response pointer survives this call. On error or unwind terminate the
    /// connection. Even an ambiguous post-store failure cannot replay the head.
    pub fn serve_one(&mut self, service: impl FnOnce(Request) -> Result<Reply>) -> Result<bool> {
        self.serve_using(service, |stores| publish(stores))
    }
    fn serve_using(
        &mut self,
        service: impl FnOnce(Request) -> Result<Reply>,
        write: impl FnOnce(&mut Stores<'_>) -> Result<()>,
    ) -> Result<bool> {
        self.with_head(|b, head| {
            let r = b.direct_response(head, service)?;
            write(&mut b.stores(head, r)?)
        })
    }
    fn with_head(&mut self, work: impl FnOnce(&Bound, u16) -> Result<()>) -> Result<bool> {
        let Self {
            queue,
            bound,
            fenced,
        } = self;
        guarded(fenced, || {
            let b = bound
                .as_mut()
                .ok_or_else(|| invalid("binding is stopped"))?;
            let Some(head) = b.head()? else {
                return Ok(false);
            };
            let t = queue
                .admit(head)
                .ok_or_else(|| invalid("request admission refused"))?;
            queue
                .with_access(t, || work(b, head))
                .ok_or_else(|| invalid("ticket refused"))??;
            if !queue.finish(t) {
                return Err(invalid("cannot retire published request"));
            }
            b.cursor = b.cursor.wrapping_add(1);
            Ok(true)
        })
    }
    /// Drop the mapping before returning the resume index for a stop reply.
    pub fn stop(&mut self) -> Result<u16> {
        Ok(self.take_stopped()?.cursor)
    }
    fn take_stopped(&mut self) -> Result<Bound> {
        if self.fenced || self.bound.is_none() {
            return Err(invalid("binding not idle"));
        }
        self.fenced = true;
        if !self.queue.stop() || !self.queue.acknowledge_stop() {
            return Err(invalid("stop not acknowledged"));
        }
        Ok(self.bound.take().expect("binding present"))
    }
}

#[cfg(test)]
mod tests;
