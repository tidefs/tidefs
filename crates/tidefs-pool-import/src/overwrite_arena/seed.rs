// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Initialize a fresh regular file for mounted overwrite qualification.
//! No path to an existing file or block device can be formatted here.

use super::{refusal, Allocation, Inode, Locator, Result};
use super::writer::selection::{inode_row, logical_row, range_row, row};
use std::{fs::File, io, os::unix::fs::FileExt, path::Path};
use tidefs_canonical_frame::{
    overwrite_arena::{page::{Tree, SLOT_LIMIT}, root::{Root, TreeRoot},
        view::{encode_name_index, encode_name_leaf, InodeKey, Name, NameEdge, RetainedView},
        ArenaRef, Choice, Geometry, Identity, DATA_START, GRAIN_BYTES, SELECTOR_OFFSETS},
    DatasetId, FRAME_BYTES,
};
use tidefs_types_pool_label_core::{encode_label, features::{OVERWRITE_ARENA_INCOMPAT, POOL_LABEL_V1}, PoolLabelV1, PoolState, POOL_LABEL_SIZE};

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
    create_fixture(path, pool_name, identity, dataset, key, grains, false)
}

/// The wider-window comparison seeds two additional ordinary, allocated files.
pub fn create_fixture(path: &Path, pool_name: &str, identity: Identity, dataset: DatasetId,
    key: &[u8; 32], grains: u64, four: bool) -> Result<()> {
    let files: &[&[u8]] = if four { &[b"alpha", b"beta", b"delta", b"gamma"] } else { &[b"alpha", b"beta"] };
    if !(2 * files.len() as u64..=SLOT_LIMIT as u64).contains(&grains) || identity.pool == [0; 16] || identity.member == [0; 16]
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

    let names: Vec<_> = files.iter().enumerate()
        .map(|(i, name)| Name { inode: InodeKey(i as u64 + 2, 1), name }).collect();
    let mut seed = Seed { file, dataset, next: 0, first_sequence: files.len() as u64 + 1 };
    let leaf = seed.page(|r, frame| encode_name_leaf(dataset, r, &names, frame)
        .map_err(|error| refusal(format!("encode arena seed name leaf: {error:?}"))))?;
    let namespace = seed.page(|r, frame| encode_name_index(dataset, r, &[NameEdge { first: names[0].name, leaf }], frame)
        .map_err(|error| refusal(format!("encode arena seed name index: {error:?}"))))?;
    let root = Inode { name: Vec::new(), mode: 0o040755, size: 0,
        uid: rustix::process::geteuid().as_raw(), gid: rustix::process::getegid().as_raw(), nlink: 2,
        data_version: 1, metadata_version: 1, times_ns: [0; 4], subtree_revision: 1 };
    let mut inode_rows = vec![[0; 104]; files.len() + 1];
    inode_rows[0] = inode_row(super::ROOT_INODE, &root);
    let mut logical_rows = vec![[0; 88]; files.len()];
    let mut physical_rows = Vec::with_capacity(grains as usize);
    let mut body = vec![0; GRAIN_BYTES as usize];
    for (index, name) in names.into_iter().enumerate() {
        let grain = index as u64;
        let birth = (1, grain + 1);
        body.fill(0x41 + grain as u8);
        file.write_all_at(&body, geometry.data_offset(grain).expect("seed grain")).map_err(device)?;
        logical_rows[index] = logical_row(((name.inode, 0), Locator { grain, birth, digest: *blake3::hash(&body).as_bytes() }));
        physical_rows.push(range_row(grain, Allocation { birth, introduced: 1, death: 0 }));
        inode_rows[index + 1] = inode_row(name.inode, &Inode { name: Vec::new(), mode: 0o100644,
            size: GRAIN_BYTES, uid: 0, gid: 0, nlink: 1, data_version: 1, metadata_version: 1,
            times_ns: [0; 4], subtree_revision: 1 });
    }
    physical_rows.extend((files.len() as u64..grains).map(|g| row(&[g])));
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
