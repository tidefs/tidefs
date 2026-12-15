// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Project exact receipted filesystem pairs from admitted raw Pool ancestry.
use super::{authenticated_commit, envelope, wire};
use crate::{
    blake3,
    ordinary::{
        dirty, placement, pool_keys_wire as keys,
        pool_root_wire::{Dataset, Root},
        publish::WriteBase,
        raw_inventory_wire::{Kind, Row},
        receipt::read_plain,
        record_wire::{checksum64, name_key, RECORD_HEADER_LEN_U64},
        rollover::row_header,
        Member,
    },
};
use kernel::{
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

type Key = [u8; 32];
const ROOT_LIMIT: usize = 4096;
const KEY_LIMIT: usize = 32768;
const READ_LIMIT: u64 = 64 * 1024 * 1024;
const OBJECT_LIMIT: usize = 1024 * 1024;

struct Source<'a> {
    member: &'a Member,
    base: &'a WriteBase,
    rows: &'a [Row],
    receipt: Key,
    read: u64,
    budget_hit: bool,
}

impl Source<'_> {
    fn versions(&self, key: Key) -> &[Row] {
        let at = self.rows.partition_point(|r| r.key < key);
        &self.rows[at..at + self.rows[at..].partition_point(|r| r.key == key)]
    }

    fn read(&mut self, row: Row, max: usize) -> Result<Option<KVVec<u8>>> {
        let Some(next) = self.read.checked_add(row.len).filter(|n| *n <= READ_LIMIT) else {
            self.budget_hit = true;
            return Ok(None);
        };
        if row.len > max as u64 {
            return Ok(None);
        }
        self.read = next;
        let (header, range) = row_header(self.member, row, self.receipt)?;
        read_plain(self.member, header, range, max).map(Some)
    }

    fn proof(&mut self, row: Row, key: Key) -> Result<Option<placement::RootAuthority>> {
        let Some(bytes) = self.read(row, placement::SINGLETON_V3_BYTES)? else {
            return Ok(None);
        };
        Ok(placement::decode(
            &bytes,
            key,
            self.base.id.device_guid,
            self.base.placement_epoch,
            self.base.reserved,
        ))
    }

    fn pair(&self, key: Key, frontier: u64) -> Option<(Row, Row)> {
        let [body] = self.versions(key) else {
            return None;
        };
        let [proof] = self.versions(keys::placement_receipt_key(key)) else {
            return None;
        };
        (body.kind == Kind::Current
            && proof.kind == Kind::Current
            && body.sequence < proof.sequence
            && proof.sequence < frontier)
            .then_some((*body, *proof))
    }

    fn object(&mut self, key: Key, frontier: u64, max: usize) -> Result<Option<KVVec<u8>>> {
        let Some((row, receipt)) = self.pair(key, frontier) else {
            return Ok(None);
        };
        let Some(proof) = self.proof(receipt, key)? else {
            return Ok(None);
        };
        if row.len != proof.len {
            return Ok(None);
        }
        Ok(self
            .read(row, max)?
            .filter(|b| blake3::hash(b).as_bytes() == &proof.digest))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Expected {
    Digest(Key),
    Superblock(Key, u64),
    Manifest(Key, u64),
    Edge(u64),
}
impl Expected {
    fn matches(self, bytes: &[u8]) -> bool {
        match self {
            Self::Digest(digest) => blake3::hash(bytes).as_bytes() == &digest,
            Self::Superblock(d, c) => {
                envelope::matches_digest(wire::ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN, bytes, &d, c)
            }
            Self::Manifest(d, c) => {
                envelope::matches_digest(wire::ROOT_AUTHENTICATION_MANIFEST_DOMAIN, bytes, &d, c)
            }
            Self::Edge(sum) => checksum64(bytes) == sum,
        }
    }
}

struct Visit {
    expected: Expected,
    frontier: u64,
    protect: bool,
}
struct Graph {
    entries: RBTree<Key, Visit>,
    count: usize,
}
impl Graph {
    fn mark(&mut self, key: Key, expected: Expected, frontier: u64, protect: bool) -> Result<bool> {
        if let Some(old) = self.entries.get(&key) {
            // Newest roots are visited first. Stable manifest keys may recur.
            // A disagreement never supplies retirement authority.
            return Ok(old.expected == expected && (!protect || old.protect));
        }
        if self.count == KEY_LIMIT {
            return Ok(false);
        }
        self.count += 1;
        drop(self.entries.insert(RBTreeNode::new(
            key,
            Visit {
                expected,
                frontier,
                protect,
            },
            GFP_KERNEL,
        )?));
        Ok(true)
    }
}

fn supported(root: &Root<'_>) -> bool {
    root.replica.is_none()
        && root.pack_directory.is_none()
        && root.member_frontiers.len() == 24
        && root.reclaim_cursors.is_empty()
        && root.reclaim_indexes.is_empty()
        && root.dataset_count() == 1
}

fn protection_present(rows: &[Row]) -> bool {
    let keys = [
        b"tidefs-snapshot-extent-pins".as_slice(),
        b"tidefs-dead-object-reclaim-queue",
        b"tidefs-filesystem-reclaim-queue-v1",
        b"tidefs-compaction-publish-manifest",
    ]
    .map(name_key);
    rows.iter().any(|r| {
        r.kind == Kind::Current
            && (keys.contains(&r.key)
                || r.key.starts_with(b"TFSRQE1\0")
                || r.key.starts_with(b"TFSPDEL1"))
    })
}

#[inline(never)]
fn walk(
    src: &mut Source<'_>,
    graph: &mut Graph,
    root: Dataset,
    frontier: u64,
    protect: bool,
    key: &[u8; 32],
) -> Result<bool> {
    let Some(signed) = src.object(root.key, frontier, wire::AUTHENTICATED_COMMIT_BYTES)? else {
        return Ok(!protect);
    };
    if blake3::hash(&signed).as_bytes() != &root.digest {
        return Ok(false);
    }
    let commit = match authenticated_commit(&signed, root.generation, key) {
        Ok(commit) => commit,
        // Missing or differently authenticated older histories cannot nominate objects.
        Err(_) => return Ok(!protect),
    };
    let auth = commit.authentication.as_ref().ok_or_else(dirty)?;
    let mk = envelope::metadata_key(root.id, &wire::manifest_name(commit.transaction));
    let sk = envelope::metadata_key(root.id, &wire::superblock_name(commit.transaction));
    let Some(manifest) = src.object(mk, frontier, wire::MANIFEST_INLINE_BYTES)? else {
        return Ok(!protect);
    };
    let len = usize::try_from(commit.manifest_entries)
        .ok()
        .and_then(|n| n.checked_mul(wire::MANIFEST_ROW_BYTES))
        .and_then(|n| n.checked_add(wire::MANIFEST_HEADER));
    if manifest.starts_with(wire::MANIFEST_PAGE_MAGIC) || len != Some(manifest.len()) {
        return Ok(!protect);
    }
    envelope::verify_manifest(&manifest, &commit, auth, sk)?;
    if protect {
        let Some(sb) = src.object(sk, frontier, OBJECT_LIMIT)? else {
            return Ok(false);
        };
        envelope::verify_superblock(&sb, &commit, auth)?;
    }
    for (k, expected) in [
        (root.key, Expected::Digest(root.digest)),
        (
            mk,
            Expected::Manifest(auth.manifest_digest, commit.manifest_checksum),
        ),
        (
            sk,
            Expected::Superblock(auth.superblock_digest, commit.superblock_checksum),
        ),
    ] {
        if !graph.mark(k, expected, frontier, protect)? {
            return Ok(false);
        }
    }
    for row in manifest[wire::MANIFEST_HEADER..].chunks_exact(wire::MANIFEST_ROW_BYTES) {
        let k = row[4..36].try_into().map_err(|_| dirty())?;
        if k == sk && envelope::u16_at(row, 0)? == 1 {
            continue;
        }
        if !graph.mark(
            k,
            Expected::Edge(envelope::u64_at(row, 36)?),
            frontier,
            protect,
        )? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[inline(never)]
fn ancestry(
    src: &mut Source<'_>,
    graph: &mut Graph,
    key: &[u8; 32],
) -> Result<Option<(u64, bool)>> {
    let canonical = keys::canonical_root_key();
    let mut next = src.base.choice.receipt.ok_or_else(dirty)?.sequence;
    let mut retained = next;
    let mut generation = u64::MAX;
    for i in 0..ROOT_LIMIT {
        if i >= 2 && src.budget_hit {
            return Ok(Some((retained, false)));
        }
        let receipts = src.versions(src.receipt);
        let Ok(at) = receipts.binary_search_by_key(&next, |r| r.sequence) else {
            return Ok((i >= 2).then_some((retained, true)));
        };
        let receipt = receipts[at];
        let roots = src.versions(canonical);
        let Some(root) = roots
            .binary_search_by_key(&(next - 1), |r| r.sequence)
            .ok()
            .map(|j| roots[j])
        else {
            return Ok(None);
        };
        if receipt.kind == Kind::Retired || root.kind == Kind::Retired || root.end != receipt.start
        {
            return Ok(None);
        }
        let (header, _) = row_header(src.member, receipt, src.receipt)?;
        let Some(proof) = src.proof(receipt, canonical)? else {
            return Ok((i >= 2 && src.budget_hit).then_some((retained, false)));
        };
        if proof.generation >= generation || proof.len != root.len {
            return Ok(None);
        }
        generation = proof.generation;
        let Some(bytes) = src.read(root, placement::MAX_ROOT_BYTES)? else {
            return Ok((i >= 2 && src.budget_hit).then_some((retained, false)));
        };
        if blake3::hash(&bytes).as_bytes() != &proof.digest
            || (i == 0 && bytes.as_slice() != src.base.pool_root.as_slice())
        {
            return Ok(None);
        }
        let pool = Root::decode(&bytes).map_err(|_| dirty())?;
        if !supported(&pool) {
            // A Pool created without a filesystem has no graph to nominate.
            // Any other authority or dataset kind keeps the raw prefix.
            let empty = i >= 2
                && pool.dataset_count() == 0
                && pool.reclaim_cursors.is_empty()
                && pool.reclaim_indexes.is_empty()
                && pool.replica.is_none()
                && pool.pack_directory.is_none()
                && header.raw_receipt_parent == Some(0);
            return Ok(empty.then_some((retained, true)));
        }
        let dataset = pool.dataset(0).ok_or_else(dirty)?;
        if dataset.kind != 1
            || dataset.reserved != 0
            || dataset.id != src.base.reference.id
            || !walk(src, graph, dataset, root.sequence, i < 2, key)?
        {
            return Ok(None);
        }
        if i == 1 {
            retained = next;
        }
        match header.raw_receipt_parent {
            Some(0) => return Ok((i >= 1).then_some((retained, true))),
            Some(parent) if parent < next => next = parent,
            _ => return Ok(None),
        }
    }
    Ok(Some((retained, false)))
}

#[inline(never)]
pub(super) fn project(
    member: &Member,
    base: &WriteBase,
    rows: &[Row],
    key: &[u8; 32],
) -> Result<Option<KVVec<Row>>> {
    let pool = Root::decode(&base.pool_root).map_err(|_| dirty())?;
    if !supported(&pool) || protection_present(rows) {
        return Ok(None);
    }
    let canonical = keys::canonical_root_key();
    let receipt = keys::placement_receipt_key(canonical);
    let high = keys::generation_high_water_key();
    let mut src = Source {
        member,
        base,
        rows,
        receipt,
        read: 0,
        budget_hit: false,
    };
    let mut graph = Graph {
        entries: RBTree::new(),
        count: 0,
    };
    let Some((retained, complete)) = ancestry(&mut src, &mut graph, key)? else {
        return Ok(None);
    };
    let mut protected = RBTree::new();
    for (&k, visit) in graph.entries.iter().filter(|(_, v)| v.protect) {
        if src.pair(k, visit.frontier).is_none() {
            return Ok(None);
        }
        for p in [k, keys::placement_receipt_key(k)] {
            drop(protected.insert(RBTreeNode::new(p, (), GFP_KERNEL)?));
        }
    }
    let mut omitted = RBTree::new();
    for (&k, v) in graph.entries.iter() {
        let proof = keys::placement_receipt_key(k);
        if v.protect
            || k == proof
            || graph.entries.get(&proof).is_some()
            || [canonical, receipt, high]
                .iter()
                .any(|r| [k, proof].contains(r))
            || [k, proof].iter().any(|r| protected.get(r).is_some())
        {
            continue;
        }
        let Some(bytes) = src.object(k, v.frontier, OBJECT_LIMIT)? else {
            continue;
        };
        if !v.expected.matches(&bytes) {
            continue;
        }
        for p in [k, proof] {
            drop(omitted.insert(RBTreeNode::new(p, (), GFP_KERNEL)?));
        }
    }
    // If the budget prevented a complete pass, keep ancestry for the next
    // refill. Historical roots outside the newest two are nominations only.
    let complete = complete && !src.budget_hit;
    let mut keep = KVVec::new();
    for &r in rows {
        if omitted.get(&r.key).is_some()
            || (complete
                && r.key == canonical
                && r.kind != Kind::Current
                && r.sequence < retained - 1)
            || (complete && r.key == receipt && r.sequence < retained)
            || (r.key == high && r.kind != Kind::Current)
        {
            continue;
        }
        keep.push(r, GFP_KERNEL)?;
    }
    Ok((keep.len() < rows.len()).then_some(keep))
}
