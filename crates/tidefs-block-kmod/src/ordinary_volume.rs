// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Export of a verified ordinary volume on one held raw member.
use super::{
    dirty, open,
    ordinary_object::{sort, Object, Objects, SelectedObject},
    ordinary_receipt::corrupt,
    unsupported,
    volume_map_wire::{self, Leaf, Node, Reference, Span},
    volume_root_wire::{map_level, Volume, BLOCK, CHUNK, LEAF_BLOCKS},
    Member,
};
use core::{ffi::c_void, ptr::NonNull};
use kernel::{
    error::{code, from_err_ptr},
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

// Limits apply even to correctly authenticated graphs. A small raw prefix
// can otherwise encode a much larger traversal by sharing objects.
const MAX_GRAPH_BYTES: usize = 64 * 1024 * 1024;
const MAX_REFERENCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXTENTS: usize = 16384;
const MAX_VISITS: usize = 4096;

pub(super) struct Extent {
    start: u64,
    end: u64,
    offset: usize,
    backing: usize,
}

enum Backing {
    Selected(KBox<SelectedObject>),
    Full(Object),
}

impl Backing {
    fn copy(
        &self, member: &Member, workspace: Option<&mut [u8]>, from: usize, out: &mut [u8],
    ) -> Result<()> {
        let end = from.checked_add(out.len()).ok_or(code::EIO)?;
        let mut copy = |body: &[u8]| {
            out.copy_from_slice(body.get(from..end).ok_or(code::EIO)?);
            Ok(())
        };
        match self {
            Self::Selected(object) => object.with_body(member, workspace, copy),
            Self::Full(object) => copy(&object.read(member, CHUNK)?),
        }
    }
}

fn budget(left: &mut usize, bytes: usize) -> Result<()> {
    *left = left.checked_sub(bytes).ok_or_else(unsupported)?;
    Ok(())
}

struct Allocation {
    digest: [u8; 32],
    length: usize,
    backing: usize,
}

// Entries never outlive this leaf's walk under one held Member and one
// Objects authority. Slices of one admitted allocation share its backing.
#[inline(never)]
fn admit_span(
    objects: &Objects<'_>,
    span: Span,
    seen: &mut Option<RBTree<[u8; 32], Allocation>>,
    remaining: &mut usize,
    reference_budget: &mut Option<usize>,
    backings: &mut KVVec<Backing>,
) -> Result<usize> {
    let Reference { key, digest } = span.reference;
    let length = usize::from(span.object_blocks) * BLOCK as usize;
    if let Some(old) = seen.as_ref().and_then(|seen| seen.get(&key)) {
        if old.digest != digest || old.length != length {
            return Err(dirty());
        }
        return Ok(old.backing);
    }
    let object = objects.locate(key, digest, false)?;
    if object.payload_len() != length as u64 {
        return Err(corrupt(
            object.payload_offset(),
            "volume span payload has the wrong length",
        ));
    }
    budget(remaining, length)?;
    let index = backings.len();
    let backing = if let Some(seen) = seen {
        let admitted = object.select(objects.member, length)?;
        let had_budget = reference_budget.is_some();
        let checked = admitted.keep_reference(reference_budget);
        if had_budget && reference_budget.is_none() {
            for previous in backings.iter_mut() {
                if let Backing::Selected(previous) = previous {
                    previous.discard_reference();
                }
            }
        }
        drop(seen.insert(RBTreeNode::new(
            key,
            Allocation { digest, length, backing: index },
            GFP_KERNEL,
        )?));
        Backing::Selected(checked)
    } else {
        object.read(objects.member, length)?;
        Backing::Full(object)
    };
    backings.push(backing, GFP_KERNEL)?;
    Ok(index)
}

#[inline(never)]
pub(super) fn inspect(
    objects: &Objects<'_>,
    volume: &Volume,
    clean_read_only: bool,
) -> Result<Verified> {
    if volume.capacity > i64::MAX as u64 || !volume.physical.is_power_of_two() {
        return Err(unsupported());
    }
    let mut extents = KVVec::new();
    let mut backings = KVVec::new();
    let Some((key, digest)) = volume.map else {
        return Ok(Verified { volume: *volume, extents, backings, clean_read_only, usage: Usage::default() });
    };
    let mut remaining = MAX_GRAPH_BYTES;
    let mut reference_budget = clean_read_only.then_some(MAX_REFERENCE_BYTES);
    let mut visits = 0;
    let mut pending = KVVec::new();
    pending.push(
        (
            0u64,
            Some(map_level(volume.capacity)),
            Reference { key, digest },
        ),
        GFP_KERNEL,
    )?;
    while let Some((prefix, level, reference)) = pending.pop() {
        visits += 1;
        if visits > MAX_VISITS {
            return Err(unsupported());
        }
        let object = objects.locate(reference.key, reference.digest, false)?;
        let limit = if level.is_some() {
            volume_map_wire::map_len(256)
        } else {
            volume_map_wire::leaf_len(u64::from(LEAF_BLOCKS))
        };
        let bytes = object.read(objects.member, limit as usize)?;
        budget(&mut remaining, bytes.len())?;
        if let Some(level) = level {
            let node = Node::decode(bytes.as_slice())
                .map_err(|why| corrupt(object.payload_offset(), why))?;
            if node.level != level {
                return Err(corrupt(
                    object.payload_offset(),
                    "volume map level differs from its parent",
                ));
            }
            for (digit, reference) in node.children() {
                let child = prefix | (u64::from(digit) << (u32::from(level) * 8));
                if child >= volume.capacity.div_ceil(CHUNK as u64) {
                    return Err(corrupt(
                        object.payload_offset(),
                        "volume map child is beyond capacity",
                    ));
                }
                pending.push((child, level.checked_sub(1), reference), GFP_KERNEL)?;
            }
        } else {
            let leaf = Leaf::decode(bytes.as_slice())
                .map_err(|why| corrupt(object.payload_offset(), why))?;
            let base = prefix * CHUNK as u64;
            let mut seen = clean_read_only.then(RBTree::new);
            for span in leaf.spans() {
                let start = base + u64::from(span.start) * u64::from(BLOCK);
                let end = start + u64::from(span.count) * u64::from(BLOCK);
                if end > volume.capacity || extents.len() == MAX_EXTENTS {
                    return Err(unsupported());
                }
                let backing = admit_span(
                    objects, span, &mut seen, &mut remaining, &mut reference_budget, &mut backings,
                )?;
                extents.push(
                    Extent {
                        start,
                        end,
                        backing,
                        offset: usize::from(span.offset) * BLOCK as usize,
                    },
                    GFP_KERNEL,
                )?;
            }
        }
    }
    sort(extents.as_mut_slice(), |a, b| a.start < b.start);
    let usage = Usage {
        extents: extents.len(),
        bytes: MAX_GRAPH_BYTES - remaining,
        visits,
    };
    Ok(Verified { volume: *volume, extents, backings, clean_read_only, usage })
}

#[derive(Clone, Copy, Default)]
pub(super) struct Usage {
    pub(super) extents: usize,
    pub(super) bytes: usize,
    pub(super) visits: usize,
}

impl Usage {
    pub(super) fn within_budget(&self) -> bool {
        self.extents <= MAX_EXTENTS && self.bytes <= MAX_GRAPH_BYTES && self.visits <= MAX_VISITS
    }
}

pub(super) struct Verified {
    pub(super) volume: Volume,
    pub(super) extents: KVVec<Extent>,
    backings: KVVec<Backing>,
    clean_read_only: bool,
    pub(super) usage: Usage,
}

impl Verified {
    fn frame_workspace(&self) -> Option<KVVec<u8>> {
        let len = self.backings.iter().filter_map(|backing| match backing {
            Backing::Selected(object) => Some(object.frame_len()),
            Backing::Full(_) => None,
        }).max()?;
        // Keep attach usable under pressure; a read can still use its
        // previous per-frame allocation if this optional workspace fails.
        KVVec::from_elem(0u8, len, GFP_KERNEL).ok()
    }

    // This output is private scratch. Only the block worker can publish
    // it, after every intersected extent (and the request layout) succeeds.
    fn stage_read(
        &self, member: &Member, mut workspace: Option<&mut [u8]>, byte: u64, out: &mut [u8],
    ) -> Result<()> {
        let stop = byte.checked_add(out.len() as u64)
            .filter(|&end| end <= self.volume.capacity)
            .ok_or(code::EINVAL)?;
        if byte % u64::from(BLOCK) != 0 || out.len() % BLOCK as usize != 0 || out.is_empty() {
            return Err(code::EINVAL);
        }
        let first = self.extents.partition_point(|extent| extent.end <= byte);
        let mut next = byte;
        for extent in &self.extents[first..] {
            if extent.start >= stop {
                break;
            }
            let start = next.max(extent.start);
            let end = stop.min(extent.end);
            out[(next - byte) as usize..(start - byte) as usize].fill(0);
            let from = extent.offset + (start - extent.start) as usize;
            self.backings[extent.backing].copy(member, workspace.as_deref_mut(), from,
                &mut out[(start - byte) as usize..(end - byte) as usize])?;
            next = end;
            if next == stop {
                return Ok(());
            }
        }
        out[(next - byte) as usize..].fill(0);
        Ok(())
    }
}

struct State {
    member: Member,
    graph: Verified,
    frame_workspace: Option<KVVec<u8>>,
    writer: Option<Writer>,
}

struct Writer {
    base: crate::ordinary::publish::WriteBase,
    pages: RBTree<u64, Object>,
    fenced: bool,
}

struct Admission<'a> {
    member: &'a Member,
    write: bool,
    result: Option<Result<(Verified, Option<crate::ordinary::publish::WriteBase>)>>,
}

unsafe extern "C" fn admit(raw: *mut c_void) {
    // SAFETY: the caller keeps the job and claimed lower file alive across
    // the synchronous C worker join. Only this worker accesses the job
    // until the join. A writable claim also permits retaining conversion
    // before an upper disk or its writer becomes visible.
    let job = unsafe { &mut *raw.cast::<Admission<'_>>() };
    job.result = Some(open(job.member, job.write));
}

impl State {
    fn write(&mut self, byte: u64, data: &[u8; BLOCK as usize]) -> Result<()> {
        let writer = self.writer.as_mut().ok_or(code::EROFS)?;
        if writer.fenced {
            return Err(code::EIO);
        }
        let mut started = false;
        let result = super::ordinary_publish::advance(
            &self.member,
            &mut writer.base,
            &mut self.graph,
            &mut writer.pages,
            byte,
            data,
            &mut started,
        );
        if result.is_err() && started {
            writer.fenced = true;
        }
        result
    }

    fn checkpoint(&mut self) -> Result<()> {
        let writer = self.writer.as_mut().ok_or(code::EROFS)?;
        if writer.fenced {
            return Err(code::EIO);
        }
        let mut started = false;
        let result = super::ordinary_rollover::retire(
            &self.member,
            &mut writer.base,
            &mut started,
            super::ordinary_retirement::project,
        );
        if result.is_err() && started {
            writer.fenced = true;
        }
        result
    }

    fn flush(&self) -> Result<()> {
        if self.writer.as_ref().is_some_and(|writer| writer.fenced) {
            return Err(code::EIO);
        }
        // Every successful write includes both publication barriers. This
        // worker runs in request order and has no unacknowledged writes.
        Ok(())
    }

    fn read(&self, byte: u64, out: &mut [u8; BLOCK as usize]) -> Result<()> {
        let bytes = u64::from(BLOCK);
        if byte % bytes != 0
            || byte
                .checked_add(bytes)
                .is_none_or(|end| end > self.graph.volume.capacity)
        {
            return Err(code::EINVAL);
        }
        if let Some(writer) = &self.writer {
            if writer.fenced {
                return Err(code::EIO);
            }
            if let Some(object) = writer.pages.get(&byte) {
                out.copy_from_slice(object.read(&self.member, BLOCK as usize)?.as_slice());
                return Ok(());
            }
        }
        self.graph.stage_read(&self.member, None, byte, out)
    }
}

unsafe extern "C" {
    fn tidefs_member_admit(
        file: *mut c_void,
        state: *mut c_void,
        run: unsafe extern "C" fn(*mut c_void),
    );
    fn tidefs_ordinary_disk_add(
        state: *mut c_void,
        bytes: u64,
        physical: u32,
        write: bool,
        clean_read_only: bool,
    ) -> *mut c_void;
    fn tidefs_rw_disk_del(disk: *mut c_void);
}

pub(crate) struct Disk {
    disk: NonNull<c_void>,
    _state: KBox<State>,
}
impl Disk {
    #[inline(never)] // Keep registration separate from legacy module init.
    pub(crate) fn load(fd: u32, write: bool) -> Result<Self> {
        let member = Member::claim(fd, write)?;
        let mut job = Admission {
            member: &member,
            write,
            result: None,
        };
        // SAFETY: C lends the job to a single worker and joins it before
        // returning. The caller retains the claim, even when admission fails.
        unsafe {
            tidefs_member_admit(
                member.as_raw(),
                (&mut job as *mut Admission<'_>).cast(),
                admit,
            )
        };
        let (graph, write_base) = job.result.ok_or(code::EIO)??;
        let writer = match write_base {
            Some(base) => Some(Writer {
                base,
                pages: RBTree::new(),
                fenced: false,
            }),
            None if write => return Err(code::EIO),
            None => None,
        };
        let (bytes, physical) = (graph.volume.capacity, graph.volume.physical);
        let clean_read_only = graph.clean_read_only;
        let frame_workspace = if clean_read_only { graph.frame_workspace() } else { None };
        let mut state = KBox::new(
            State {
                member,
                graph,
                frame_workspace,
                writer,
            },
            GFP_KERNEL,
        )?;
        let raw = (&mut *state as *mut State).cast();
        // SAFETY: Box allocation remains stable until C drains the workqueue.
        let disk = from_err_ptr(unsafe { tidefs_ordinary_disk_add(raw, bytes, physical, write, clean_read_only) })?;
        Ok(Self {
            disk: NonNull::new(disk).ok_or(code::EIO)?,
            _state: state,
        })
    }
}
impl Drop for Disk {
    fn drop(&mut self) {
        // SAFETY: owns this registration; no C borrow survives unregister and drain.
        unsafe { tidefs_rw_disk_del(self.disk.as_ptr()) };
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_operate(
    state: *mut c_void,
    op: u32,
    byte: u64,
    buf: *mut [u8; BLOCK as usize],
) -> i32 {
    // SAFETY: the ordered worker lends the live state and its disjoint
    // sector buffer uniquely. No lower bio uses this upper disk.
    let (state, buf) = unsafe { (&mut *state.cast::<State>(), &mut *buf) };
    match op {
        0 => state.read(byte, buf),
        1 => state.write(byte, buf),
        2 => state.flush(),
        3 => state.checkpoint(),
        _ => Err(unsupported()),
    }
    .map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_stage_read(
    state: *mut c_void,
    byte: u64,
    buf: *mut u8,
    len: usize,
) -> i32 {
    // SAFETY: the ordered worker uniquely lends the registration and `len`
    // initialized bytes of disjoint private output scratch. Its frame
    // workspace is owned by the registration and is disjoint from `out`.
    let (state, out) = unsafe { (&mut *state.cast::<State>(), core::slice::from_raw_parts_mut(buf, len)) };
    if !state.graph.clean_read_only || state.writer.is_some() {
        return unsupported().to_errno();
    }
    state.graph.stage_read(&state.member, state.frame_workspace.as_deref_mut(), byte, out)
        .map_or_else(|e| e.to_errno(), |()| 0)
}
