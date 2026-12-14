// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Initialize a fresh regular file for mounted overwrite qualification.
//! No path to an existing file or block device can be formatted here.

use super::{refusal, Allocation, Inode, Locator, Result};
use super::writer::selection::{inode_row, logical_row, range_row, row};
use std::{fs::File, io, os::unix::fs::FileExt, path::Path};
use tidefs_canonical_frame::{
    overwrite_arena::{page::{child_slot, Tree, SLOT_LIMIT}, root::{Root, TreeRoot},
        view::{encode_namespace, InodeKey, Name, RetainedView},
        ArenaRef, Choice, Geometry, Identity, DATA_START, GRAIN_BYTES, SELECTOR_OFFSETS},
    DatasetId, FRAME_BYTES,
};
use tidefs_types_pool_label_core::{encode_label, features::{OVERWRITE_ARENA_INCOMPAT, POOL_LABEL_V1}, PoolLabelV1, PoolState, POOL_LABEL_SIZE};

pub const MAX_SEED_GRAINS: u64 = 256;

struct Seed<'a> {
    file: &'a File,
    dataset: DatasetId,
    next: u64,
    first_sequence: u64,
}

impl Seed<'_> {
    fn page(&mut self, encode: impl FnOnce(ArenaRef, &mut [u8; FRAME_BYTES]) -> Result<ArenaRef>) -> Result<ArenaRef> {
        let slot = self.next;
        self.next += 1;
        let mut frame = [0; FRAME_BYTES];
        let reference = encode(ArenaRef { slot, epoch: 1, sequence: slot + self.first_sequence, digest: [0; 32] }, &mut frame)?;
        self.file.write_all_at(&frame, Geometry::page_offset(slot).expect("fixed seed closure")).map_err(device)?;
        Ok(reference)
    }

    fn tree(&mut self, tree: Tree, rows: &[u8]) -> Result<TreeRoot> {
        let width = tree.leaf_bytes();
        let count = rows.len() / width;
        if count > SLOT_LIMIT {
            // Fit a single internal root over balanced, ordered leaves.
            let limbs = count.div_ceil(SLOT_LIMIT);
            let mut children = Vec::with_capacity(limbs);
            let dataset = self.dataset;
            for i in 0..limbs {
                let begin = i * count / limbs * width;
                let end = (i + 1) * count / limbs * width;
                let lower = tree.row_key(&rows[begin..begin + width]).expect("exact row width");
                let upper = rows.get(end..end + width).and_then(|row| tree.row_key(row));
                let child = |reference| {
                    let mut page = TreeRoot { reference, level: 0 }.expected(dataset, tree);
                    page.lower = lower;
                    page.upper = upper;
                    page.is_root = false;
                    page
                };
                let reference = self.page(|reference, frame| child(reference).encode(&rows[begin..end], frame)
                    .map_err(|error| refusal(format!("encode arena seed leaf: {error:?}"))))?;
                children.push(child_slot(child(reference)));
            }
            let reference = self.page(|reference, frame| TreeRoot { reference, level: 1 }.expected(dataset, tree)
                .encode(children.as_flattened(), frame)
                .map_err(|error| refusal(format!("encode arena seed internal root: {error:?}"))))?;
            return Ok(TreeRoot { reference, level: 1 });
        }
        let dataset = self.dataset;
        let reference = self.page(|reference, frame| TreeRoot { reference, level: 0 }.expected(dataset, tree)
            .encode(rows, frame).map_err(|error| refusal(format!("encode arena seed tree: {error:?}"))))?;
        Ok(TreeRoot { reference, level: 0 })
    }
}

fn device(error: io::Error) -> super::ImportError { refusal(format!("seed arena member: {error}")) }

/// Publish a new regular member name only after the initialized image is
/// durable. The parent must be an existing dedicated scratch directory.
/// The format starts with two initialized grains and retained view ID 1.
/// This is deliberately not a Pool create/replace or migration interface.
pub fn create_disposable(path: &Path, pool_name: &str, identity: Identity, dataset: DatasetId,
    key: &[u8; 32], grains: u64) -> Result<()> {
    create_disposable_layout(path, pool_name, identity, dataset, key, grains, false)
}

/// The wide layout adds an initialized second alpha grain without moving beta.
pub fn create_disposable_layout(path: &Path, pool_name: &str, identity: Identity, dataset: DatasetId,
    key: &[u8; 32], grains: u64, wide_alpha: bool) -> Result<()> {
    if !(4..=MAX_SEED_GRAINS).contains(&grains) || identity.pool == [0; 16] || identity.member == [0; 16]
        || dataset.0 == [0; 16] || *key == [0; 32] || !pool_name.starts_with("arena-qa-")
        || pool_name.len() > 63 || !pool_name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    { return Err(refusal("invalid disposable arena identity, key, name, or grain count")); }
    let parent = path.parent().filter(|p| p.is_absolute() && p.is_dir())
        .ok_or_else(|| refusal("disposable arena needs an absolute path in an existing scratch directory"))?;
    if path.file_name().is_none() { return Err(refusal("missing arena member file name")); }
    match path.symlink_metadata() {
        Ok(_) => return Err(refusal("disposable arena cannot replace an existing path")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {},
        Err(error) => return Err(device(error)),
    }
    let bytes = DATA_START + GRAIN_BYTES * grains + POOL_LABEL_SIZE as u64;
    let geometry = Geometry::from_member_bytes(bytes, POOL_LABEL_SIZE as u64)
        .ok_or_else(|| refusal("invalid disposable arena geometry"))?;
    let temp = tempfile::NamedTempFile::new_in(parent).map_err(device)?;
    let file = temp.as_file();
    file.set_len(bytes).map_err(device)?;
    let mut label = PoolLabelV1::new(identity.pool, identity.member, pool_name);
    label.pool_state = PoolState::Exported;
    label.features_incompat = POOL_LABEL_V1 | OVERWRITE_ARENA_INCOMPAT;
    label.device_capacity_bytes = bytes;
    let mut labels = vec![0; POOL_LABEL_SIZE];
    encode_label(&label, &mut labels).map_err(|error| refusal(format!("encode arena seed label: {error:?}")))?;
    file.write_all_at(&labels, 0).map_err(device)?;
    file.write_all_at(&labels, bytes - POOL_LABEL_SIZE as u64).map_err(device)?;

    let names = [Name { inode: InodeKey(2, 1), name: b"alpha" }, Name { inode: InodeKey(3, 1), name: b"beta" }];
    let initialized = if wide_alpha { 3 } else { 2 };
    let mut seed = Seed { file, dataset, next: 0, first_sequence: initialized + 1 };
    let namespace = seed.page(|r, frame| encode_namespace(dataset, r, &names, frame)
        .map_err(|error| refusal(format!("encode arena seed namespace: {error:?}"))))?;
    let mut inode_rows = [[0; 104]; 2];
    let mut logical_rows = Vec::with_capacity(initialized as usize);
    let mut physical_rows = Vec::with_capacity(grains as usize);
    let mut body = vec![0; GRAIN_BYTES as usize];
    for (index, name) in names.into_iter().enumerate() {
        let count = if index == 0 && wide_alpha { 2 } else { 1 };
        for ordinal in 0..count {
            let grain = if ordinal == 0 { index as u64 } else { 2 };
            let birth = (1, grain + 1);
            body.fill(0x41 + grain as u8);
            file.write_all_at(&body, geometry.data_offset(grain).expect("seed grain")).map_err(device)?;
            logical_rows.push(logical_row(((name.inode, ordinal), Locator { grain, birth, digest: *blake3::hash(&body).as_bytes() })));
            physical_rows.push(range_row(grain, Allocation { birth, introduced: 1, death: 0 }));
        }
        inode_rows[index] = inode_row(name.inode, &Inode { name: Vec::new(), mode: 0o100644,
            size: count * GRAIN_BYTES, uid: 0, gid: 0, data_version: 1, metadata_version: 1,
            times_ns: [0; 4], subtree_revision: 1 });
    }
    physical_rows.sort_unstable_by_key(|row| u64::from_le_bytes(row[..8].try_into().expect("physical row key")));
    physical_rows.extend((initialized..grains).map(|g| row(&[g])));
    let inode = seed.tree(Tree::Inode, &inode_rows.concat())?;
    let logical = seed.tree(Tree::LogicalGrain, &logical_rows.concat())?;
    let mut root = Root { dataset, namespace, inode, logical,
        physical: seed.tree(Tree::PhysicalGrain, &physical_rows.concat())?,
        retirement: seed.tree(Tree::Retirement, &[])?,
        retained: seed.tree(Tree::Retained, &[])?,
    };
    let placeholder = ArenaRef { slot: 0, epoch: 1, sequence: 0, digest: [0; 32] };
    let genesis = Choice { generation: 1, predecessor: [0; 32], root: placeholder };
    let first = seed.page(|reference, frame| root.encode(identity, geometry, Choice { root: reference, ..genesis }, frame)
        .map_err(|error| refusal(format!("encode arena seed root: {error:?}"))))?;
    let mut frame = [0; FRAME_BYTES];
    let predecessor = Choice { root: first, ..genesis }.encode(key, identity, &mut frame)
        .map_err(|error| refusal(format!("encode arena seed predecessor: {error:?}")))?.tag();
    let view = RetainedView { namespace, inode, logical };
    let view = seed.page(|r, frame| view.encode(dataset, r, 1, 1, frame)
        .map_err(|error| refusal(format!("encode arena seed retained view: {error:?}"))))?;
    let mut retained_row = row::<72>(&[1, 1, view.slot, view.epoch, view.sequence]);
    retained_row[40..].copy_from_slice(&view.digest);
    root.retained = seed.tree(Tree::Retained, &retained_row)?;
    let selected = Choice { generation: 2, predecessor, root: placeholder };
    let reference = seed.page(|reference, frame| root.encode(identity, geometry, Choice { root: reference, ..selected }, frame)
        .map_err(|error| refusal(format!("encode arena selected seed root: {error:?}"))))?;
    let selected = Choice { root: reference, ..selected };
    super::super::overwrite_arena_graph::verify(file, geometry, selected, root)
        .map_err(|error| refusal(format!("verify new arena seed: {error}")))?;
    file.sync_all().map_err(device)?;
    selected.encode(key, identity, &mut frame).map_err(|error| refusal(format!("encode arena seed selector: {error:?}")))?;
    for offset in SELECTOR_OFFSETS { file.write_all_at(&frame, offset).map_err(device)?; }
    file.sync_all().map_err(device)?;
    temp.persist_noclobber(path).map_err(|error| device(error.error))?;
    File::open(parent).and_then(|directory| directory.sync_all()).map_err(device)
}
