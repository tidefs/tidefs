// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Export of a verified ordinary volume on one held raw member.
use super::{
    blake3, dirty, open,
    ordinary_receipt::{corrupt, read_plain},
    ordinary_root, pool_keys_wire,
    raw_inventory_wire::Row,
    record_wire::{self, CheckedRecordRange, Header, RecordKind, RECORD_HEADER_LEN},
    unsupported,
    volume_map_wire::{self, Leaf, Node, Reference},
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
pub(super) const MAX_RECORDS: usize = 65536;
const MAX_GRAPH_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXTENTS: usize = 16384;
const MAX_VISITS: usize = 4096;

// Use constant stack scratch instead of generic small-sort arrays whose
// stack size scales with the element type.
#[inline(never)]
pub(super) fn sort<T>(items: &mut [T], less: impl Fn(&T, &T) -> bool) {
    let sift = |items: &mut [T], mut pos: usize, end: usize| {
        while pos < end / 2 {
            let mut child = pos * 2 + 1;
            if child + 1 < end && less(&items[child], &items[child + 1]) {
                child += 1;
            }
            if !less(&items[pos], &items[child]) {
                break;
            }
            items.swap(pos, child);
            pos = child;
        }
    };
    for i in (0..items.len() / 2).rev() {
        sift(items, i, items.len());
    }
    for end in (1..items.len()).rev() {
        items.swap(0, end);
        sift(items, 0, end);
    }
}

pub(super) struct Entry {
    key: [u8; 32],
    sequence: u64,
    at: u64,
    len: u64,
    checksum: u64,
    live: bool,
}

type IndexNode = RBTreeNode<[u8; 32], Entry>;

pub(super) struct Index(KVVec<Entry>, RBTree<[u8; 32], Entry>);
impl Index {
    pub(super) fn new() -> Self {
        Self(KVVec::new(), RBTree::new())
    }

    pub(super) fn push(&mut self, record: Header, at: u64) -> Result<()> {
        if self.0.len() == MAX_RECORDS {
            return Err(unsupported());
        }
        Ok(self.0.push(Self::entry(record, at), GFP_KERNEL)?)
    }

    fn entry(record: Header, at: u64) -> Entry {
        Entry {
            key: record.key,
            sequence: record.sequence,
            at,
            len: record.payload_len,
            checksum: record.payload_checksum,
            live: record.kind == RecordKind::Put,
        }
    }

    // Reserve all nodes before the first lower write. The ordered worker
    // installs them without further I/O or allocation after confirmation.
    pub(super) fn stage(record: Header, at: u64) -> Result<IndexNode> {
        Ok(RBTreeNode::new(
            record.key,
            Self::entry(record, at),
            GFP_KERNEL,
        )?)
    }

    pub(super) fn install(&mut self, node: IndexNode) {
        drop(self.1.insert(node));
    }

    pub(super) fn push_current(&mut self, row: &Row) -> Result<()> {
        if self.0.len() == MAX_RECORDS {
            return Err(unsupported());
        }
        Ok(self.0.push(
            Entry {
                key: row.key,
                sequence: row.sequence,
                at: row.start,
                len: row.len,
                checksum: row.checksum,
                live: true,
            },
            GFP_KERNEL,
        )?)
    }

    pub(super) fn seal(&mut self) {
        sort(self.0.as_mut_slice(), |a, b| {
            (&a.key, a.sequence) < (&b.key, b.sequence)
        });
    }

    pub(super) fn has_pending_deletions(&self) -> bool {
        let prefix = b"TFSPDEL1";
        let first = self.0.partition_point(|entry| &entry.key[..8] < prefix);
        let rows = &self.0[first..];
        for (i, entry) in rows.iter().enumerate() {
            if !entry.key.starts_with(prefix) {
                break;
            }
            if rows.get(i + 1).is_none_or(|next| next.key != entry.key) && entry.live {
                return true;
            }
        }
        false
    }

    pub(super) fn contains(&self, key: [u8; 32]) -> bool {
        self.last(key).is_some()
    }

    fn last(&self, key: [u8; 32]) -> Option<&Entry> {
        if let Some(hit) = self.1.get(&key) {
            return hit.live.then_some(hit);
        }
        let n = self.0.partition_point(|entry| entry.key <= key);
        let hit = self.0.get(n.checked_sub(1)?)?;
        (hit.key == key && hit.live).then_some(hit)
    }

    pub(super) fn current(
        &self,
        member: &Member,
        end: u64,
        receipt: [u8; 32],
        key: [u8; 32],
    ) -> Result<Option<(Header, CheckedRecordRange)>> {
        let Some(entry) = self.last(key) else {
            return Ok(None);
        };
        let mut bytes = [0; RECORD_HEADER_LEN];
        member.read_exact(entry.at, &mut bytes)?;
        let record = record_wire::decode_header(&bytes, || Some(receipt))
            .ok()
            .filter(|r| {
                r.kind == RecordKind::Put
                    && r.key == key
                    && r.sequence == entry.sequence
                    && r.format_version == record_wire::RECORD_FORMAT_VERSION
                    && r.payload_len == entry.len
                    && r.payload_checksum == entry.checksum
            })
            .ok_or_else(|| corrupt(entry.at, "indexed record identity changed"))?;
        let range =
            record_wire::checked_record_range(record.format_version, record.payload_len, entry.at)
                .filter(|range| range.end_offset <= end)
                .ok_or_else(dirty)?;
        Ok(Some((record, range)))
    }
}

pub(super) struct Objects<'a> {
    pub(super) index: &'a Index,
    pub(super) member: &'a Member,
    pub(super) end: u64,
    pub(super) canonical_receipt_key: [u8; 32],
    pub(super) device: [u8; 16],
    pub(super) epoch: u64,
    pub(super) reserved: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Object {
    record: Header,
    range: CheckedRecordRange,
    digest: [u8; 32],
}
impl Object {
    pub(super) fn from_frame(frame: &super::ordinary_publish::Frame<'_>, digest: [u8; 32]) -> Self {
        Self {
            record: frame.header,
            range: frame.range,
            digest,
        }
    }

    #[inline(never)]
    pub(super) fn read(&self, member: &Member, max: usize) -> Result<KVVec<u8>> {
        let bytes = read_plain(member, self.record, self.range, max)?;
        if *blake3::hash(bytes.as_slice()).as_bytes() != self.digest {
            return Err(corrupt(
                self.range.payload_offset,
                "referenced immutable object digest mismatch",
            ));
        }
        Ok(bytes)
    }
}

impl Objects<'_> {
    #[inline(never)]
    pub(super) fn locate(&self, reference: Reference, require_receipt: bool) -> Result<Object> {
        let key = reference.key;
        let receipt_key = pool_keys_wire::placement_receipt_key(key);
        if key == self.canonical_receipt_key
            || receipt_key == self.canonical_receipt_key
            || key == receipt_key
        {
            return Err(dirty());
        }
        let (record, range) = self
            .index
            .current(self.member, self.end, self.canonical_receipt_key, key)?
            .ok_or_else(|| corrupt(self.end, "missing referenced immutable object"))?;
        if let Some((receipt, placement)) = self.index.current(
            self.member,
            self.end,
            self.canonical_receipt_key,
            receipt_key,
        )? {
            // V3 singleton receipt is fixed-size. The world around this
            // export cannot choose a replica or repair a missing payload.
            let wire = read_plain(
                self.member,
                receipt,
                placement,
                ordinary_root::SINGLETON_V3_BYTES,
            )?;
            ordinary_root::decode(wire.as_slice(), key, self.device, self.epoch, self.reserved)
                .filter(|a| a.digest == reference.digest && a.len == record.payload_len)
                .ok_or_else(|| {
                    corrupt(
                        placement.payload_offset,
                        "placement disagrees with immutable object reference",
                    )
                })?;
        } else if require_receipt {
            return Err(corrupt(
                self.end,
                "missing placement receipt for referenced volume root",
            ));
        }
        // Ordinary Pool reads also allow an absent conventional receipt.
        // Still require the active raw record, verified framing and the full
        // caller's expected digest. A present invalid receipt never falls back.
        Ok(Object {
            record,
            range,
            digest: reference.digest,
        })
    }
}

pub(super) struct Extent {
    start: u64,
    end: u64,
    offset: usize,
    object: Object,
}

fn budget(left: &mut usize, bytes: usize) -> Result<()> {
    *left = left.checked_sub(bytes).ok_or_else(unsupported)?;
    Ok(())
}

#[inline(never)]
pub(super) fn inspect(objects: &Objects<'_>, volume: &Volume) -> Result<(KVVec<Extent>, Usage)> {
    if volume.capacity > i64::MAX as u64 || !volume.physical.is_power_of_two() {
        return Err(unsupported());
    }
    let mut extents = KVVec::new();
    let Some((key, digest)) = volume.map else {
        return Ok((extents, Usage::default()));
    };
    let mut remaining = MAX_GRAPH_BYTES;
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
        let object = objects.locate(reference, false)?;
        let limit = if level.is_some() {
            volume_map_wire::map_len(256)
        } else {
            volume_map_wire::leaf_len(u64::from(LEAF_BLOCKS))
        };
        let bytes = object.read(objects.member, limit as usize)?;
        budget(&mut remaining, bytes.len())?;
        if let Some(level) = level {
            let node = Node::decode(bytes.as_slice())
                .map_err(|why| corrupt(object.range.payload_offset, why))?;
            if node.level != level {
                return Err(corrupt(
                    object.range.payload_offset,
                    "volume map level differs from its parent",
                ));
            }
            for (digit, reference) in node.children() {
                let child = prefix | (u64::from(digit) << (u32::from(level) * 8));
                if child >= volume.capacity.div_ceil(CHUNK as u64) {
                    return Err(corrupt(
                        object.range.payload_offset,
                        "volume map child is beyond capacity",
                    ));
                }
                pending.push((child, level.checked_sub(1), reference), GFP_KERNEL)?;
            }
        } else {
            let leaf = Leaf::decode(bytes.as_slice())
                .map_err(|why| corrupt(object.range.payload_offset, why))?;
            let base = prefix * CHUNK as u64;
            for span in leaf.spans() {
                let start = base + u64::from(span.start) * u64::from(BLOCK);
                let end = start + u64::from(span.count) * u64::from(BLOCK);
                if end > volume.capacity || extents.len() == MAX_EXTENTS {
                    return Err(unsupported());
                }
                let object = objects.locate(span.reference, false)?;
                let len = usize::from(span.object_blocks) * BLOCK as usize;
                if object.record.payload_len != len as u64 {
                    return Err(corrupt(
                        object.range.payload_offset,
                        "volume span payload has the wrong length",
                    ));
                }
                budget(&mut remaining, len)?;
                object.read(objects.member, len)?;
                extents.push(
                    Extent {
                        start,
                        end,
                        object,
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
    Ok((extents, usage))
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
    pub(super) usage: Usage,
}

struct State {
    member: Member,
    graph: Verified,
    writer: Option<Writer>,
}

struct Writer {
    base: super::ordinary_receipt::WriteBase,
    pages: RBTree<u64, Object>,
    fenced: bool,
}

struct Admission<'a> {
    member: &'a Member,
    write: bool,
    result: Option<Result<(Verified, Option<super::ordinary_receipt::WriteBase>)>>,
}

unsafe extern "C" fn admit(raw: *mut c_void) {
    // SAFETY: the caller keeps the job and claimed lower file alive across
    // the synchronous C worker join. Only this worker accesses the job
    // until the join. The shared Member lends only positioned read I/O.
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
        let mut window_full = false;
        let mut result = super::ordinary_publish::advance(
            &mut self.member,
            &mut writer.base,
            &mut self.graph,
            &mut writer.pages,
            byte,
            data,
            &mut started,
            &mut window_full,
        );
        if window_full {
            debug_assert!(!started);
            result = super::ordinary_rollover::rotate(&mut self.member, &mut writer.base, &mut started);
            if result.is_ok() {
                started = false;
                window_full = false;
                result = super::ordinary_publish::advance(
                    &mut self.member,
                    &mut writer.base,
                    &mut self.graph,
                    &mut writer.pages,
                    byte,
                    data,
                    &mut started,
                    &mut window_full,
                );
            }
        }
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
        let n = self
            .graph
            .extents
            .partition_point(|extent| extent.end <= byte);
        let Some(extent) = self
            .graph
            .extents
            .get(n)
            .filter(|extent| extent.start <= byte)
        else {
            out.fill(0);
            return Ok(());
        };
        let payload = extent.object.read(&self.member, CHUNK)?;
        let start = extent.offset + (byte - extent.start) as usize;
        out.copy_from_slice(
            payload
                .get(start..start + BLOCK as usize)
                .ok_or(code::EIO)?,
        );
        Ok(())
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
                member.file.as_ptr(),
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
        let mut state = KBox::new(
            State {
                member,
                graph,
                writer,
            },
            GFP_KERNEL,
        )?;
        let raw = (&mut *state as *mut State).cast();
        // SAFETY: Box allocation remains stable until C drains the workqueue.
        let disk = from_err_ptr(unsafe { tidefs_ordinary_disk_add(raw, bytes, physical, write) })?;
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
        _ => Err(unsupported()),
    }
    .map_or_else(|e| e.to_errno(), |()| 0)
}
