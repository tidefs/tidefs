// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded signed graph verification over an admitted, receipted read source.
use super::*;
use crate::content::{decode_content_layout, try_validate_chunk_bytes_with_get, validate_content_layout};
use tidefs_pool_runtime::DatasetRootRef;

/// A chunk already accepted by the signed layout, with its borrowed frame.
/// The exact read source, not this row, authenticates the raw birth.
#[cfg_attr(not(test), allow(dead_code))] // No coverage consumer until unchanged state is also checked.
pub(super) struct CheckedChunk<'a> {
    pub inode: InodeId,
    pub offset: u64,
    pub len: u64,
    pub key: ObjectKey,
    pub frame: &'a [u8],
}

fn refuse(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

/// The source authenticates each exact payload and receipt and owns the
/// cumulative ledger. Return the checked bytes and receipt generation;
/// this verifier never selects or publishes a root.
pub(super) fn read_graph<S>(
    reference: DatasetRootRef,
    auth: RootAuthenticationKey,
    ledger: &mut S,
    admit_rows: impl FnOnce(&S, u64, u64) -> Result<()>,
    mut read: impl FnMut(&mut S, ObjectKey, bool) -> Result<(Vec<u8>, u64)>,
    observe: impl FnMut(CheckedChunk<'_>) -> Result<()>,
) -> Result<FileSystemState> {
    let (bytes, _) = read(ledger, reference.object_key, true)?;
    let root = decode_root_commit(&bytes)?;
    if blake3::hash(&bytes).as_bytes() != &reference.digest
        || root.generation != reference.semantic_generation
    {
        return Err(refuse("staged root does not match the typed reference"));
    }
    validate_root_authentication_record(&root, auth)?;
    if root.inode_count > 8 || root.manifest_entry_count > 32 {
        return Err(refuse("rebake exceeds signed graph caps"));
    }
    let keyspace = FilesystemObjectKeyspace::new(reference.dataset_id);
    let (superblock_bytes, manifest, _) =
        read_authenticated_transaction_envelope(&root, auth, keyspace, |part, key| {
            if part == TransactionEnvelopePart::Page {
                return Err(refuse("rebake does not read paged manifests"));
            }
            read(ledger, key, true).map(|row| Some(row.0))
        })?;
    let superblock = decode_candidate_superblock(&root, &superblock_bytes)?;
    let mut state = validate_graph(
        &root, (&superblock, &superblock_bytes), &manifest, keyspace, ledger, admit_rows, read, observe,
    )?;
    state.set_inode_authority_dataset_id(*reference.dataset_id.as_bytes());
    Ok(state)
}

// Also used when the caller already read and authenticated the envelope.
#[allow(clippy::too_many_arguments)] // The caller supplies admission, read and observation operations.
pub(super) fn validate_graph<S>(
    root: &RootCommitRecord,
    superblock: (&SuperblockRecord, &[u8]),
    manifest: &TransactionManifestRecord,
    keyspace: FilesystemObjectKeyspace,
    ledger: &mut S,
    admit_rows: impl FnOnce(&S, u64, u64) -> Result<()>,
    mut read: impl FnMut(&mut S, ObjectKey, bool) -> Result<(Vec<u8>, u64)>,
    mut observe: impl FnMut(CheckedChunk<'_>) -> Result<()>,
) -> Result<FileSystemState> {
    let (superblock, superblock_bytes) = superblock;
    // The envelope already read the superblock. The source supplies
    // the admission policy and charges exact costs at issue.
    use TransactionManifestObjectRole::*;
    let (mut metadata_reads, mut content_reads) = (0, 0);
    for row in &manifest.entries {
        match row.role {
            TransactionSuperblock => (),
            TransactionInode | TransactionDirectory | DirectoryPage
            | TransactionSnapshotCatalogEntry | TransactionExtentMap => metadata_reads += 1,
            VersionedContent | VersionedContentChunk => content_reads += 1,
        }
    }
    admit_rows(ledger, metadata_reads, content_reads)?;
    if superblock
        .inode_allocation_bitmap
        .iter()
        .map(|word| u64::from(word.count_ones()))
        .sum::<u64>()
        != root.inode_count
    {
        return Err(refuse("rebake bitmap differs from the signed inode count"));
    }
    let mut objects = BTreeMap::new();
    for row in &manifest.entries {
        if let Some(bytes) =
            validate_pool_transaction_metadata_entry_with(row, root, keyspace, |key, _| {
                read(ledger, key, true).map(|row| row.0)
            })?
        {
            objects.insert(row.object_key, bytes);
        }
    }
    let metadata = MetadataSource::Candidate(&objects);
    let materialized = load_state_from_superblock_for_content_inspection(
        metadata,
        superblock,
        root.transaction_id,
        &manifest.entries,
        keyspace,
    )?;
    let signed: BTreeMap<_, _> = manifest
        .entries
        .iter()
        .map(|row| (row.object_key, row))
        .collect();
    validate_transaction_manifest_matches_loaded_state_with_content(
        metadata,
        root,
        &materialized,
        manifest,
        superblock_bytes,
        |inode| content_rows(inode, keyspace, &signed, |key| read(ledger, key, false), &mut observe),
        keyspace,
    )?;
    Ok(materialized.state)
}

fn content_rows(
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    signed: &BTreeMap<ObjectKey, &TransactionManifestEntry>,
    mut read: impl FnMut(ObjectKey) -> Result<(Vec<u8>, u64)>,
    observe: &mut impl FnMut(CheckedChunk<'_>) -> Result<()>,
) -> Result<Vec<TransactionManifestEntry>> {
    use TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
    if inode.size == 0 {
        return Ok(Vec::new());
    }
    let key = keyspace.content(inode.inode_id, inode.data_version);
    let row = signed
        .get(&key)
        .copied()
        .filter(|row| row.role == VersionedContent)
        .ok_or_else(|| refuse("rebake layout missing from signed rows"))?;
    let (bytes, _) = read(key)?;
    if checksum64(&bytes) != row.checksum {
        return Err(refuse("rebake layout checksum mismatch"));
    }
    let layout = decode_content_layout(&bytes)?;
    validate_content_layout(inode.inode_id, inode, &layout)?;
    let mut rows = vec![row.clone()];
    if let ContentLayout::Chunked(layout) = layout {
        for chunk in layout.chunks.iter().filter(|chunk| !chunk.is_hole()) {
            let key = keyspace.content_chunk(inode.inode_id, chunk.data_version, chunk.chunk_index);
            let row = signed
                .get(&key)
                .copied()
                .filter(|row| row.role == VersionedContentChunk && row.checksum == chunk.checksum)
                .ok_or_else(|| refuse("rebake chunk missing from signed rows"))?;
            let (bytes, generation) = read(key)?;
            if generation != chunk.placement_receipt_generation
                || try_validate_chunk_bytes_with_get(inode.inode_id, chunk, &bytes, |_| {
                    Err(refuse("rebake does not read dedup redirect targets"))
                })?
                .is_none()
            {
                return Err(refuse("rebake chunk disagrees with signed layout"));
            }
            let offset = chunk.chunk_index.checked_mul(u64::from(layout.chunk_size))
                .ok_or_else(|| refuse("signed chunk offset overflows"))?;
            observe(CheckedChunk {
                inode: inode.inode_id, offset, len: u64::from(chunk.len), key, frame: &bytes,
            })?;
            rows.push(row.clone());
        }
    }
    Ok(rows)
}
