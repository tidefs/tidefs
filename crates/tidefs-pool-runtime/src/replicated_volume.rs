// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use super::*;

// A clustered member currently serves a single fixed Raft domain per Pool.
// This is an applied projection, not evidence that any entry is committed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Binding {
    pub dataset: DatasetId,
    pub genesis: [u8; 32],
    pub journal: [u8; 32],
    pub head: [u8; 32], // zero denotes no successful write since genesis
}

const MAGIC: &[u8; 8] = b"TFSPAPP1";
const RECORD_BYTES: usize = 8 + 8 + 8 + 32 * 4;
const EMPTY: [u8; 32] = [0; 32];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommittedVolumeWrite {
    pub index: u64,
    pub term: u64,
    /// Digest of the exact committed operation bytes, not just its payload.
    pub entry: [u8; 32],
    pub before: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PublishedVolumeWrite {
    pub write: CommittedVolumeWrite,
    pub after: [u8; 32],
}

impl Binding {
    pub(super) fn encode(self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(self.dataset.as_bytes());
        bytes.extend_from_slice(&self.genesis);
        bytes.extend_from_slice(&self.journal);
        bytes.extend_from_slice(&self.head);
    }

    pub(super) fn decode(bytes: &[u8], offset: &mut usize) -> Result<Self> {
        let dataset = DatasetId::from_bytes(take_array(bytes, offset)?);
        let genesis = take_array(bytes, offset)?;
        let journal = take_array(bytes, offset)?;
        let head = take_array(bytes, offset)?;
        if genesis == EMPTY || journal == EMPTY {
            return Err(bad());
        }
        Ok(Self {
            dataset,
            genesis,
            journal,
            head,
        })
    }
}

fn bad() -> PoolRuntimeError {
    PoolRuntimeError::CorruptRoot("invalid replicated volume publication")
}

fn object_key(digest: [u8; 32]) -> ObjectKey {
    let mut name = [0; 40];
    name[..8].copy_from_slice(MAGIC);
    name[8..].copy_from_slice(&digest);
    ObjectKey::from_name(name)
}

fn encode(prev: [u8; 32], write: CommittedVolumeWrite, after: [u8; 32]) -> [u8; RECORD_BYTES] {
    let mut bytes = [0; RECORD_BYTES];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..16].copy_from_slice(&write.index.to_le_bytes());
    bytes[16..24].copy_from_slice(&write.term.to_le_bytes());
    bytes[24..56].copy_from_slice(&write.entry);
    bytes[56..88].copy_from_slice(&write.before);
    bytes[88..120].copy_from_slice(&after);
    bytes[120..].copy_from_slice(&prev);
    bytes
}

fn load(pool: &Pool, digest: [u8; 32]) -> Result<(PublishedVolumeWrite, [u8; 32])> {
    let bytes = load_immutable_ref(
        pool,
        ImmutableObjectRef {
            object_key: object_key(digest),
            digest,
        },
    )?;
    if bytes.len() != RECORD_BYTES || &bytes[..8] != MAGIC {
        return Err(bad());
    }
    let mut offset = 8;
    let write = CommittedVolumeWrite {
        index: take_u64(&bytes, &mut offset)?,
        term: take_u64(&bytes, &mut offset)?,
        entry: take_array(&bytes, &mut offset)?,
        before: take_array(&bytes, &mut offset)?,
    };
    let after = take_array(&bytes, &mut offset)?;
    let prev = take_array(&bytes, &mut offset)?;
    if write.index == 0
        || write.term == 0
        || write.entry == EMPTY
        || write.before == EMPTY
        || after == EMPTY
    {
        return Err(bad());
    }
    Ok((PublishedVolumeWrite { write, after }, prev))
}

pub(super) fn verify_head(pool: &Pool, root: &CanonicalPoolRoot) -> Result<()> {
    if let Some(binding) = root.replicated_volume {
        let current = selected(root, binding)?;
        let expected = if binding.head == EMPTY {
            binding.genesis
        } else {
            load(pool, binding.head)?.0.after
        };
        if current.digest != expected {
            return Err(bad());
        }
    }
    Ok(())
}

fn selected(root: &CanonicalPoolRoot, binding: Binding) -> Result<DatasetRootRef> {
    root.dataset_roots
        .get(&binding.dataset)
        .copied()
        .filter(|r| r.kind == DatasetRootKind::Volume)
        .ok_or_else(bad)
}

fn walk(
    pool: &Pool,
    root: &CanonicalPoolRoot,
    mut visit: impl FnMut([u8; 32], PublishedVolumeWrite),
) -> Result<()> {
    let Some(binding) = root.replicated_volume else {
        return Ok(());
    };
    let mut expected = selected(root, binding)?.digest;
    let mut head = binding.head;
    let mut upper: Option<CommittedVolumeWrite> = None;
    while head != EMPTY {
        let (receipt, prev) = load(pool, head)?;
        if receipt.after != expected
            || upper.is_some_and(|p| receipt.write.index >= p.index || receipt.write.term > p.term)
        {
            return Err(bad());
        }
        visit(head, receipt);
        upper = Some(receipt.write);
        expected = receipt.write.before;
        head = prev;
    }
    if expected != binding.genesis {
        return Err(bad());
    }
    Ok(())
}

pub(super) fn retain(
    pool: &Pool,
    root: &CanonicalPoolRoot,
    keys: &mut Vec<ObjectKey>,
) -> Result<()> {
    walk(pool, root, |digest, _| keys.push(object_key(digest)))
}

impl PoolRuntime {
    /// Inspect an unbound volume for fresh cluster genesis. This reports the
    /// selected root and geometry, not authority to start or replace a voter.
    pub fn verified_cluster_seed(&self, path: &str) -> Result<(DatasetRootRef, VolumeGeometry)> {
        if self.root.replicated_volume.is_some() {
            return Err(PoolRuntimeError::InvalidVolume(
                "Pool is already bound to a voter quorum; use its original genesis",
            ));
        }
        let volume = self.open_volume(path)?;
        visit_volume_root_object_keys(&self.pool, &volume.root, &mut |_| ())?;
        Ok((volume.committed_reference, volume.geometry()))
    }

    /// Bind an exact, verified seed before the voter can apply writes. Reopen
    /// must check `replicated_volume_history` against the stable committed log
    /// before granting any authority; this method alone does not do that.
    pub fn bind_replicated_volume(
        &mut self,
        path: &str,
        dataset: [u8; 16],
        genesis: [u8; 32],
        journal: [u8; 32],
    ) -> Result<()> {
        self.ensure_external_mutation_authority("bind replicated volume")?;
        if self.pending_metadata.is_some() || journal == EMPTY || self.root.replicated_volume.is_some() {
            return Err(bad());
        }
        let dataset = DatasetId::from_bytes(dataset);
        self.ensure_volume_not_exported(dataset, "binding replicated volume")?;
        self.verify_volume_commit(path, *dataset.as_bytes(), genesis)?;
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        next.replicated_volume = Some(Binding {
            dataset,
            genesis,
            journal,
            head: EMPTY,
        });
        self.publish_root(next)
    }

    /// Read the journal identity from the selected binding, if enrolled. A
    /// different binding is not an unbound seed. The caller must match the
    /// returned identity and the committed history before serving anything.
    pub fn replicated_volume_journal(
        &self,
        path: &str,
        dataset: [u8; 16],
        genesis: [u8; 32],
    ) -> Result<Option<[u8; 32]>> {
        let Some(binding) = self.root.replicated_volume else {
            return Ok(None);
        };
        let volume = self.open_volume(path)?;
        if binding.dataset.as_bytes() != &dataset
            || binding.genesis != genesis
            || binding.dataset != volume.dataset_id
        {
            return Err(bad());
        }
        visit_volume_root_object_keys(&self.pool, &volume.root, &mut |_| ())?;
        Ok(Some(binding.journal))
    }

    /// Successful write stamps in increasing Raft order. No old data roots
    /// need to stay alive; the entries name their exact digests only.
    pub fn replicated_volume_history(&self) -> Result<Vec<PublishedVolumeWrite>> {
        if self.root.replicated_volume.is_none() {
            return Err(bad());
        }
        let mut writes = Vec::new();
        walk(&self.pool, &self.root, |_, receipt| writes.push(receipt))?;
        writes.reverse();
        Ok(writes)
    }

    /// First-time apply, after the caller validates commitment, custody and
    /// operation deduplication. Replayed publications are consumed from the
    /// verified history instead of calling this method a second time.
    pub fn apply_replicated_volume_write(
        &mut self,
        path: &str,
        write: CommittedVolumeWrite,
        block: u64,
        payload: &[u8],
    ) -> Result<[u8; 32]> {
        let binding = self.root.replicated_volume.ok_or_else(bad)?;
        let mut volume = self.open_volume(path)?;
        if volume.dataset_id != binding.dataset
            || volume.committed_reference.digest != write.before
            || write.index == 0
            || write.term == 0
            || write.entry == EMPTY
        {
            return Err(bad());
        }
        if binding.head != EMPTY {
            let (last, _) = load(&self.pool, binding.head)?;
            if last.after != write.before
                || last.write.index >= write.index
                || last.write.term > write.term
            {
                return Err(bad());
            }
        } else if binding.genesis != write.before {
            return Err(bad());
        }
        volume.write_blocks(self, block, payload)?;
        volume.flush_inner(
            self,
            Some(write),
            None,
            super::LocalVolumePublication::ORDINARY,
            &mut || {},
        )?;
        Ok(volume.committed_reference.digest)
    }

    pub(super) fn publish_replicated_volume_root(
        &mut self,
        reference: DatasetRootRef,
        root_bytes: &[u8],
        write: CommittedVolumeWrite,
        objects: &[(ObjectKey, Vec<u8>)],
    ) -> Result<()> {
        self.ensure_publishable()?;
        if self.pending_metadata.is_some() {
            return Err(bad());
        }
        let mut binding = self.root.replicated_volume.ok_or_else(bad)?;
        if binding.dataset != reference.dataset_id
            || selected(&self.root, binding)?.digest != write.before
        {
            return Err(bad());
        }
        let receipt = encode(binding.head, write, reference.digest);
        binding.head = *blake3::hash(&receipt).as_bytes();
        let pair: [(ObjectKey, &[u8]); 2] = [
            (reference.object_key, root_bytes),
            (object_key(binding.head), &receipt),
        ];
        // The ordinary aligned write has one changed leaf and its map path.
        // Borrow their bytes and seal the entire graph and receipt before
        // attempting to select the successor. This uses only Data credit.
        let entries = objects.iter().map(|(key, bytes)| (*key, bytes.as_slice())).chain(pair);
        let count = objects.len() + pair.len();
        let mut inline = [(ObjectKey::default(), &[][..]); 32];
        if count <= inline.len() {
            for (slot, entry) in inline.iter_mut().zip(entries) {
                *slot = entry;
            }
            self.stage_immutable_dependencies(&inline[..count])?;
        } else {
            self.stage_immutable_dependencies(&entries.collect::<Vec<_>>())?;
        }
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        next.dataset_roots.insert(binding.dataset, reference);
        next.replicated_volume = Some(binding);
        self.publish_root(next)
    }
}

pub(super) fn record_size() -> u64 {
    RECORD_BYTES as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{create_volume, runtime};

    #[test]
    fn replicated_publications_reopen_once_with_exact_history_and_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 61);
        let seed = owner.dataset_root(id).unwrap().digest;
        let journal = [42; 32];
        let mut stale = owner.open_volume("vol").unwrap();
        stale.write_blocks(&owner, 2, &[8; 4096]).unwrap();
        owner
            .bind_replicated_volume("vol", *id.as_bytes(), seed, journal)
            .unwrap();
        assert!(stale.flush(&mut owner).is_err());
        assert!(owner.open_volume_export("vol").is_err());
        let first = CommittedVolumeWrite {
            index: 4,
            term: 1,
            entry: [4; 32],
            before: seed,
        };
        let second = CommittedVolumeWrite {
            index: 7,
            term: 2,
            entry: [7; 32],
            before: seed,
        };
        // Pre-publication cut: the bound media has not applied the first write.
        drop(stale);
        drop(owner);
        let mut owner = runtime(dir.path());
        assert!(owner.replicated_volume_history().unwrap().is_empty());
        assert_eq!(
            owner
                .apply_replicated_volume_write("vol", first, 3, &[0; 4096])
                .unwrap(),
            seed
        );
        let after = owner
            .apply_replicated_volume_write("vol", second, 9, &[9; 4096])
            .unwrap();
        assert_ne!(after, seed);
        let cut = owner.dataset_root(id).copied().unwrap();
        let objects = owner.canonical_root_object_keys().unwrap();
        assert!(owner.resize_volume("vol", 2 * 1024 * 1024).is_err());
        drop(owner);

        let mut owner = runtime(dir.path());
        assert!(owner
            .bind_replicated_volume("vol", *id.as_bytes(), seed, journal)
            .is_err());
        assert_eq!(
            owner
                .replicated_volume_journal("vol", *id.as_bytes(), seed)
                .unwrap(),
            Some(journal)
        );
        assert_eq!(
            owner.replicated_volume_history().unwrap(),
            vec![
                PublishedVolumeWrite {
                    write: first,
                    after: seed
                },
                PublishedVolumeWrite {
                    write: second,
                    after
                },
            ]
        );
        assert_eq!(owner.canonical_root_object_keys().unwrap(), objects);
        let mut wrong = second;
        wrong.entry = [99; 32];
        wrong.before = after;
        assert!(owner
            .apply_replicated_volume_write("vol", second, 9, &[9; 4096])
            .is_err());
        assert!(owner
            .apply_replicated_volume_write("vol", wrong, 9, &[7; 4096])
            .is_err());
        assert_eq!(owner.dataset_root(id), Some(&cut));
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 9, 1).unwrap(), [9; 4096]);
        assert_eq!(volume.read_blocks(&owner, 2, 2).unwrap(), [0; 8192]);
    }

    #[test]
    fn occupied_apply_receipt_refuses_before_writing_the_new_graph() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 63);
        let before = *owner.dataset_root(id).unwrap();
        owner.bind_replicated_volume("vol", *id.as_bytes(), before.digest, [42; 32]).unwrap();
        let write = CommittedVolumeWrite {
            index: 4,
            term: 1,
            entry: [4; 32],
            before: before.digest,
        };
        let payload = [0x6a; 4096];
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 6, &payload).unwrap();
        let (next, graph) = volume.prepare_dirty_successor(&owner, None).unwrap();
        assert!(!graph.is_empty());
        let receipt = encode(EMPTY, write, next.reference.digest);
        let key = object_key(*blake3::hash(&receipt).as_bytes());
        owner.pool.put(DeviceIoClass::Data, key, b"conflicting apply record").unwrap();
        drop(volume);
        for (key, _) in &graph {
            assert!(owner.pool.get(DeviceIoClass::Data, *key).unwrap().is_none());
        }
        assert!(matches!(
            owner.apply_replicated_volume_write("vol", write, 6, &payload),
            Err(PoolRuntimeError::Store(StoreError::ImmutableKeyOccupied { key: found }))
                if found == key
        ));
        drop(owner);
        let owner = runtime(dir.path());
        assert_eq!(owner.dataset_root(id), Some(&before));
        assert!(owner.replicated_volume_history().unwrap().is_empty());
        for (key, _) in graph {
            assert!(owner.pool.get(DeviceIoClass::Data, key).unwrap().is_none());
        }
        assert_eq!(owner.open_volume("vol").unwrap().read_blocks(&owner, 6, 1).unwrap(), [0; 4096]);
    }

    #[test]
    #[cfg(feature = "root-sync-fault")]
    fn uncertain_publish_recovers_one_matching_root_and_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 62);
        let seed = owner.dataset_root(id).unwrap().digest;
        owner
            .bind_replicated_volume("vol", *id.as_bytes(), seed, [42; 32])
            .unwrap();
        let write = CommittedVolumeWrite {
            index: 4,
            term: 1,
            entry: [4; 32],
            before: seed,
        };
        owner.fail_next_root_sync_for_test(std::io::Error::other("publication result unknown"));
        let bytes = [0x6a; 4096];
        assert!(matches!(
            owner.apply_replicated_volume_write("vol", write, 6, &bytes),
            Err(PoolRuntimeError::PublicationOutcomeUncertain(_))
        ));
        assert!(owner
            .apply_replicated_volume_write("vol", write, 6, &bytes)
            .is_err());
        drop(owner);
        let mut owner = runtime(dir.path());
        let after = match owner.replicated_volume_history().unwrap().as_slice() {
            [] => {
                assert_eq!(owner.dataset_root(id).unwrap().digest, seed);
                assert_eq!(
                    owner
                        .open_volume("vol")
                        .unwrap()
                        .read_blocks(&owner, 6, 1)
                        .unwrap(),
                    [0; 4096]
                );
                owner
                    .apply_replicated_volume_write("vol", write, 6, &bytes)
                    .unwrap()
            }
            [receipt] => {
                assert_eq!(receipt.write, write);
                assert_eq!(receipt.after, owner.dataset_root(id).unwrap().digest);
                receipt.after
            }
            _ => panic!("a single write unexpectedly published multiple records"),
        };
        assert!(owner
            .apply_replicated_volume_write("vol", write, 6, &bytes)
            .is_err());
        assert_eq!(
            owner.replicated_volume_history().unwrap(),
            vec![PublishedVolumeWrite { write, after }]
        );
        assert_eq!(
            owner
                .open_volume("vol")
                .unwrap()
                .read_blocks(&owner, 6, 1)
                .unwrap(),
            bytes
        );
    }
}
