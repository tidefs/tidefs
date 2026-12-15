// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Direct retirement on an exclusively held ordinary volume member. An
//! inventory can drop a pair only when selected ancestry nominates it and
//! both the live graph and its retained predecessor exclude it.
use super::{
    blake3, dirty,
    ordinary_receipt::read_plain,
    ordinary_rollover::row_header,
    ordinary_root,
    placement_receipt_wire::ReceiptCursor,
    pool_keys_wire as keys,
    pool_root_wire::Root,
    raw_inventory_wire::{Kind, Row},
    record_wire::name_key,
    snapshot_root_wire, volume_keys_wire as volume_keys,
    volume_map_wire::{self as map, Leaf, Node, Reference},
    volume_root_wire::{self as volume, Volume},
    Member,
};
use crate::ordinary::publish::WriteBase;
use kernel::{
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

// A fresh current volume and one ancestor per write. A damaged, mixed, or
// too-large history is not a source of retirement authority.
const BIRTH_LIMIT: usize = 4096;
const ROOT_LIMIT: usize = 32;
const KEY_LIMIT: usize = 32_768;
const BYTE_LIMIT: usize = 64 * 1024 * 1024;

struct Visit {
    digest: [u8; 32],
    item: Item,
    birth: u64,
    protect: bool,
    frontier: u64,
}

struct Rows<'a> {
    rows: &'a [Row],
    member: &'a Member,
    base: &'a WriteBase,
    receipt: [u8; 32],
}

impl Rows<'_> {
    fn versions(&self, key: [u8; 32]) -> &[Row] {
        let at = self.rows.partition_point(|r| r.key < key);
        &self.rows[at..at + self.rows[at..].partition_point(|r| r.key == key)]
    }

    fn read(&self, row: Row, max: usize) -> Result<KVVec<u8>> {
        let (h, range) = row_header(self.member, row, self.receipt)?;
        read_plain(self.member, h, range, max)
    }

    fn placement(&self, row: Row, key: [u8; 32]) -> Result<Option<([u8; 32], u64, u64)>> {
        if row.len != ordinary_root::SINGLETON_V3_BYTES as u64 {
            return Ok(None);
        }
        let bytes = self.read(row, ordinary_root::SINGLETON_V3_BYTES)?;
        let Some(authority) = ordinary_root::decode(
            bytes.as_slice(),
            key,
            self.base.id.device_guid,
            self.base.placement_epoch,
            self.base.reserved,
        ) else {
            return Ok(None);
        };
        let generation = ReceiptCursor::new(bytes.as_slice())
            .prefix()
            .ok_or_else(dirty)?
            .generation;
        Ok(Some((authority.digest, authority.len, generation)))
    }
}

struct Seen {
    keys: RBTree<[u8; 32], Visit>,
    count: usize,
    read: usize,
}
impl Seen {
    fn new() -> Self {
        Self {
            keys: RBTree::new(),
            count: 0,
            read: 0,
        }
    }

    // `Some(true)` is the first visit. A data reference must never short
    // circuit a walk of a map even if the bytes and key happen to agree.
    fn spend(&mut self, len: u64) -> bool {
        let Some(next) = usize::try_from(len)
            .ok()
            .and_then(|n| self.read.checked_add(n))
        else {
            return false;
        };
        if next > BYTE_LIMIT {
            return false;
        }
        self.read = next;
        true
    }

    fn visit(
        &mut self,
        r: Reference,
        item: Item,
        birth: u64,
        protect: bool,
        frontier: u64,
    ) -> Result<Option<bool>> {
        if let Some(old) = self.keys.get(&r.key) {
            if old.digest != r.digest || old.item != item {
                return Ok(None);
            }
            // Walk backwards through canonical history. The first visit is
            // at the newest applicable frontier and the strongest role.
            if !protect || old.protect {
                return Ok(Some(false));
            }
            return Ok(None);
        }
        if self.count == KEY_LIMIT {
            return Ok(None);
        }
        self.count += 1;
        drop(self.keys.insert(RBTreeNode::new(
            r.key,
            Visit {
                digest: r.digest,
                item,
                birth,
                protect,
                frontier,
            },
            GFP_KERNEL,
        )?));
        Ok(Some(true))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Root(u64),
    Snapshot(u64),
    Map(u8),
    Leaf,
    Data(usize),
}

#[inline(never)]
fn walk(
    src: &Rows<'_>,
    graph: &mut Seen,
    root: Reference,
    item: Item,
    protect: bool,
    frontier: u64,
) -> Result<bool> {
    let mut pending = KVVec::new();
    pending.push((root, item), GFP_KERNEL)?;
    while let Some((r, item)) = pending.pop() {
        let versions = src.versions(r.key);
        // Missing historical branches may already have retired in a
        // previous selected checkpoint. They supply no new candidates.
        let Some(row) = versions
            .last()
            .copied()
            .filter(|row| row.kind == Kind::Current)
        else {
            if protect {
                return Ok(false);
            }
            continue;
        };
        if row.sequence >= frontier {
            if protect {
                return Ok(false);
            }
            continue;
        }
        let Some(first) = graph.visit(r, item, row.sequence, protect, frontier)? else {
            return Ok(false);
        };
        if !first {
            continue;
        }
        let max = match item {
            Item::Root(_) => volume::LEN,
            Item::Snapshot(_) => snapshot_root_wire::LEN,
            Item::Map(_) => map::map_len(256) as usize,
            Item::Leaf => map::leaf_len(u64::from(volume::LEAF_BLOCKS)) as usize,
            Item::Data(len) => {
                if row.len != len as u64 {
                    return Ok(false);
                }
                continue;
            }
        };
        if row.len > max as u64 || !graph.spend(row.len) {
            return Ok(false);
        }
        let bytes = src.read(row, max)?;
        if *blake3::hash(bytes.as_slice()).as_bytes() != r.digest {
            return Ok(false);
        }
        match item {
            Item::Root(generation) => {
                let root = Volume::decode(bytes.as_slice()).map_err(|_| dirty())?;
                if root.generation != generation {
                    return Ok(false);
                }
                if let Some((key, digest)) = root.map {
                    pending.push(
                        (
                            Reference { key, digest },
                            Item::Map(volume::map_level(root.capacity)),
                        ),
                        GFP_KERNEL,
                    )?;
                }
            }
            Item::Snapshot(generation) => {
                let desc =
                    snapshot_root_wire::Snapshot::decode(bytes.as_slice()).map_err(|_| dirty())?;
                if desc.source_kind != 2
                    || desc.generation != generation
                    || volume_keys::semantic(
                        &desc.source_id,
                        2,
                        desc.source_generation,
                        &desc.source_digest,
                        name_key,
                    ) != desc.source_key
                {
                    return Ok(false);
                }
                pending.push(
                    (
                        Reference {
                            key: desc.source_key,
                            digest: desc.source_digest,
                        },
                        Item::Root(desc.source_generation),
                    ),
                    GFP_KERNEL,
                )?;
            }
            Item::Map(level) => {
                let node = Node::decode(bytes.as_slice()).map_err(|_| dirty())?;
                if node.level != level {
                    return Ok(false);
                }
                for (_, child) in node.children() {
                    let item = level.checked_sub(1).map_or(Item::Leaf, Item::Map);
                    pending.push((child, item), GFP_KERNEL)?;
                }
            }
            Item::Leaf => {
                for span in Leaf::decode(bytes.as_slice()).map_err(|_| dirty())?.spans() {
                    pending.push(
                        (
                            span.reference,
                            Item::Data(usize::from(span.object_blocks) * volume::BLOCK as usize),
                        ),
                        GFP_KERNEL,
                    )?;
                }
            }
            Item::Data(_) => return Ok(false),
        }
    }
    Ok(true)
}

// Whole-history retirement still requires every root to be traversable.
// Local retirement may treat other rows as opaque: all of their births
// predate the exclusive writer, whose publisher modifies only its own row.
#[derive(Clone, Copy)]
enum Scope {
    AllVolumeRoots,
    ThisAttachment { first: u64, volume: [u8; 16] },
}

impl Scope {
    fn owns(self, birth: u64) -> bool {
        match self {
            Self::AllVolumeRoots => true,
            Self::ThisAttachment { first, .. } => birth >= first,
        }
    }

    fn includes(self, id: [u8; 16]) -> bool {
        match self {
            Self::AllVolumeRoots => true,
            Self::ThisAttachment { volume, .. } => id == volume,
        }
    }
}

fn supported(root: &Root<'_>, scope: Scope) -> bool {
    root.replica.is_none()
        && root.pack_directory.is_none()
        && root.reclaim_cursors.is_empty()
        && (matches!(scope, Scope::ThisAttachment { .. }) || root.reclaim_indexes.is_empty())
        && root.dataset_count() <= ROOT_LIMIT
        && {
            let mut selected = 0;
            let valid = root.datasets().filter(|r| scope.includes(r.id)).all(|r| {
                selected += 1;
                (match scope {
                    Scope::AllVolumeRoots => matches!(r.kind, 2 | 3),
                    Scope::ThisAttachment { .. } => r.kind == 2,
                }) && r.reserved == 0
                    && r.generation != 0
                    && volume_keys::semantic(&r.id, r.kind, r.generation, &r.digest, name_key) == r.key
            });
            valid && match scope {
                Scope::AllVolumeRoots => true,
                Scope::ThisAttachment { .. } => selected == 1,
            }
        }
}

#[inline(never)]
fn walk_ancestry(src: &Rows<'_>, graph: &mut Seen, selected: u64, scope: Scope) -> Result<Option<(u64, u64)>> {
    let attachment_indexes = Root::decode(&src.base.pool_root).map_err(|_| dirty())?.reclaim_indexes;
    let root_key = keys::canonical_root_key();
    let roots = src.versions(root_key);
    let receipts = src.versions(src.receipt);
    if receipts.len() > BIRTH_LIMIT || roots.len() > BIRTH_LIMIT {
        return Ok(None);
    }
    let mut prior = selected;
    let mut generation = u64::MAX;
    let mut retained_receipt = selected;
    let mut retained_root = roots.last().map(|r| r.sequence).ok_or_else(dirty)?;
    for i in 0..BIRTH_LIMIT {
        // Pre-attachment roots cannot nominate fresh objects and never
        // lose any of their physical births, including their receipts.
        if !scope.owns(prior) {
            return Ok(Some((retained_receipt, retained_root)));
        }
        let Ok(at) = receipts.binary_search_by_key(&prior, |r| r.sequence) else {
            // Store may have discarded the prefix at an earlier checkpoint.
            return Ok(Some((retained_receipt, retained_root)));
        };
        let receipt = receipts[at];
        if receipt.kind == Kind::Retired {
            return Ok(None);
        }
        let (header, _) = row_header(src.member, receipt, src.receipt)?;
        let Some((digest, len, placement_generation)) = src.placement(receipt, root_key)? else {
            return Ok(None);
        };
        if placement_generation >= generation {
            return Ok(None);
        }
        generation = placement_generation;
        let before = roots.partition_point(|r| r.sequence < receipt.sequence);
        let Some(row) = before.checked_sub(1).map(|p| roots[p]) else {
            return Ok(None);
        };
        if row.len != len || row.kind == Kind::Retired || !graph.spend(row.len) {
            return Ok(None);
        }
        let bytes = src.read(row, ordinary_root::MAX_ROOT_BYTES)?;
        if *blake3::hash(bytes.as_slice()).as_bytes() != digest {
            return Ok(None);
        }
        let root = Root::decode(bytes.as_slice()).map_err(|_| dirty())?;
        if i == 0 && bytes.as_slice() != src.base.pool_root.as_slice() {
            return Ok(None);
        }
        // The native publisher copies the entire index directory. It and
        // its dependencies already existed at the attachment boundary.
        if !supported(&root, scope) || root.reclaim_indexes != attachment_indexes {
            return Ok(None);
        }
        // A volume-only catalog may share immutable objects across clones
        // and snapshots. Mixed catalogs keep their pre-attachment births.
        for r in root.datasets().filter(|r| scope.includes(r.id)) {
            let item = if r.kind == 2 {
                Item::Root(r.generation)
            } else {
                Item::Snapshot(r.generation)
            };
            if !walk(
                src,
                graph,
                Reference {
                    key: r.key,
                    digest: r.digest,
                },
                item,
                i < 2,
                row.sequence,
            )? {
                return Ok(None);
            }
        }
        if i == 1 {
            retained_receipt = receipt.sequence;
            retained_root = row.sequence;
        }
        match header.raw_receipt_parent {
            Some(0) => return Ok(Some((retained_receipt, retained_root))),
            Some(parent) if parent < prior => prior = parent,
            _ => return Ok(None),
        }
    }
    Ok(None)
}

fn protection_present(rows: &[Row]) -> bool {
    // These are exact Store names/prefixes, not classes used to nominate
    // data. Unknown contents of a live reclaim or physical pin ledger
    // prohibit omission, including a ledger unrelated to this volume.
    let protected = [
        name_key(b"tidefs-snapshot-extent-pins"),
        name_key(b"tidefs-dead-object-reclaim-queue"),
        name_key(b"tidefs-filesystem-reclaim-queue-v1"),
        name_key(b"tidefs-compaction-publish-manifest"),
    ];
    rows.iter().any(|r| {
        r.kind == Kind::Current
            && (protected.contains(&r.key)
                || r.key.starts_with(b"TFSRQE1\0")
                || r.key.starts_with(b"TFSPDEL1"))
    })
}

#[inline(never)]
pub(super) fn project(
    member: &Member,
    base: &WriteBase,
    rows: &[Row],
    first_birth: u64,
) -> Result<Option<KVVec<Row>>> {
    let root = Root::decode(base.pool_root.as_slice()).map_err(|_| dirty())?;
    let scope = if root.datasets().any(|r| r.kind == 1) {
        Scope::ThisAttachment { first: first_birth, volume: base.reference.id }
    } else {
        Scope::AllVolumeRoots
    };
    if !supported(&root, scope) || protection_present(rows) {
        return Ok(None);
    }
    let canonical = keys::canonical_root_key();
    let receipt = keys::placement_receipt_key(canonical);
    let high = keys::generation_high_water_key();
    let src = Rows {
        rows,
        member,
        base,
        receipt,
    };
    let Some(ceiling) = src
        .versions(high)
        .last()
        .copied()
        .filter(|r| r.kind == Kind::Current)
    else {
        return Err(dirty());
    };
    if keys::decode_generation_high_water(src.read(ceiling, 64)?.as_slice())
        != Some((base.id.pool_guid, base.reserved))
    {
        return Err(dirty());
    }
    let mut graph = Seen::new();
    let selected = base.choice.receipt.ok_or_else(dirty)?.sequence;
    let Some((retained_receipt, retained_root)) = walk_ancestry(&src, &mut graph, selected, scope)? else {
        return Ok(None);
    };
    let mut omitted = RBTree::new();
    let mut verified_bytes = graph.read;
    for (key, visit) in graph.keys.iter() {
        if visit.protect || *key == canonical || *key == receipt || *key == high {
            continue;
        }
        let placement = keys::placement_receipt_key(*key);
        if [canonical, receipt, high, *key].contains(&placement)
            || graph.keys.get(&placement).is_some()
        {
            return Ok(None);
        }
        let [row] = src.versions(*key) else {
            continue;
        };
        let [proof] = src.versions(placement) else {
            continue;
        };
        if !scope.owns(row.sequence)
            || !scope.owns(proof.sequence)
            || row.kind != Kind::Current
            || proof.kind != Kind::Current
            || proof.sequence >= visit.frontier
            || proof.sequence <= row.sequence
        {
            continue;
        }
        if !src
            .placement(*proof, *key)?
            .is_some_and(|(d, len, _)| d == visit.digest && len == row.len)
        {
            continue;
        }
        // Keep the original combined verification budget, including bodies
        // that the successful ancestry walk already verified.
        let Some(total) = usize::try_from(row.len)
            .ok()
            .and_then(|n| verified_bytes.checked_add(n))
        else {
            return Ok(None);
        };
        if total > BYTE_LIMIT {
            return Ok(None);
        }
        verified_bytes = total;
        // The successful walk checked every non-data body by key and birth
        // in this same immutable inventory. Data visits checked length only.
        if visit.birth != row.sequence || matches!(visit.item, Item::Data(_)) {
            let bytes = src.read(
                *row,
                map::leaf_len(u64::from(volume::LEAF_BLOCKS)) as usize
                    + usize::from(volume::LEAF_BLOCKS) * volume::BLOCK as usize,
            )?;
            if *blake3::hash(bytes.as_slice()).as_bytes() != visit.digest {
                return Ok(None);
            }
        }
        for k in [*key, placement] {
            drop(omitted.insert(RBTreeNode::new(k, (), GFP_KERNEL)?));
        }
    }
    let mut keep = KVVec::new();
    for &r in rows {
        if scope.owns(r.sequence)
            && (omitted.get(&r.key).is_some()
                || (r.key == canonical && r.kind != Kind::Current && r.sequence < retained_root)
                || (r.key == receipt && r.sequence < retained_receipt)
                || (r.key == high && r.kind != Kind::Current))
        {
            continue;
        }
        keep.push(r, GFP_KERNEL)?;
    }
    Ok((keep.len() < rows.len()).then_some(keep))
}
