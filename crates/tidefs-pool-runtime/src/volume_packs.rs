// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded named-volume movement through the ordinary Pool publisher.

use super::*;
use tidefs_local_object_store::pool::NamedPackDirectoryCandidate;

const COALESCING_SOURCE_LIMIT: usize = include!("named_pack_source_limit.inc");
const PACK_BYTES: usize = volume_map_wire::MAX_PACK_BLOCKS as usize * volume_ranges::BLOCK;

type PlacedSlices = BTreeMap<(ObjectKey, usize, usize), (u16, [u8; 32])>;

fn retained_pack_slice(span: volume_ranges::Span, allocation: &[u8]) -> Result<&[u8]> {
    let block = volume_ranges::BLOCK;
    let begin = usize::from(span.offset) * block;
    let end = begin + usize::from(span.count) * block;
    include!("named_pack_retained_slice.inc").ok_or(PoolRuntimeError::CorruptRoot(
        "pack source slice exceeds its allocation",
    ))
}

fn set_pack_allocation(span: &mut volume_ranges::Span, page: u16, digest: [u8; 32]) {
    span.pack_page = Some(page);
    span.offset = 0;
    span.object_blocks = span.count;
    span.reference.digest = digest;
}

// A duplicate raw slice can reuse a destination, even when the pack is full.
fn place_retained_raw_slice(
    bytes: &mut Vec<u8>,
    placed: &mut PlacedSlices,
    span: &mut volume_ranges::Span,
    allocation: &[u8],
) -> Result<bool> {
    let retained = retained_pack_slice(*span, allocation)?;
    let begin = usize::from(span.offset) * volume_ranges::BLOCK;
    let identity = include!("named_pack_slice_identity.inc");
    let capacity = PACK_BYTES;
    let (page, digest) = match placed.entry(identity) {
        std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
        std::collections::btree_map::Entry::Vacant(entry) => {
            if !include!("named_pack_slice_fits.inc") {
                return Ok(false);
            }
            let page = (bytes.len() / volume_ranges::BLOCK) as u16;
            bytes.extend_from_slice(retained);
            *entry.insert((page, *blake3::hash(retained).as_bytes()))
        }
    };
    set_pack_allocation(span, page, digest);
    Ok(true)
}

// The decoded leaf bounds each nonempty slice within a 64-page pack.
// Rank by physical pages retained, not by the sum of logical slice lengths.
fn ranked_pack_sources(spans: &[volume_ranges::Span]) -> Vec<(usize, ObjectKey, u64)> {
    let mut masks = BTreeMap::new();
    for span in spans {
        let Some(page) = span.pack_page else {
            continue;
        };
        let first = page + span.offset;
        let range = (u64::MAX >> (u64::BITS - u32::from(span.count))) << first;
        *masks.entry(span.reference.object_key).or_insert(0) |= range;
    }
    let mut ranked: Vec<_> = masks
        .into_iter()
        .map(|(key, mask)| (mask.count_ones() as usize, key, mask))
        .collect();
    ranked.sort_unstable();
    ranked.truncate(COALESCING_SOURCE_LIMIT);
    ranked
}

fn fitting_pack_sources(ranked: &[(usize, ObjectKey, u64)]) -> BTreeMap<ObjectKey, u64> {
    let mut remaining = usize::from(volume_map_wire::MAX_PACK_BLOCKS);
    ranked
        .iter()
        .copied()
        .map_while(|(count, key, mask)| {
            remaining = include!("named_pack_source_charge.inc")?;
            Some((key, mask))
        })
        .collect()
}

fn append_compacted_pack(
    bytes: &mut Vec<u8>,
    spans: &mut [volume_ranges::Span],
    key: ObjectKey,
    mask: u64,
    source: &[u8],
) -> Result<()> {
    let block = volume_ranges::BLOCK;
    let base = (bytes.len() / block) as u16;
    let mut verified = BTreeSet::new();
    for span in spans {
        let Some(page) = span.pack_page else {
            continue;
        };
        if span.reference.object_key != key {
            continue;
        }
        let start = usize::from(page) * block;
        let end = start + usize::from(span.object_blocks) * block;
        let allocation = source.get(start..end).ok_or(PoolRuntimeError::CorruptRoot(
            "coalescing source allocation exceeds the pack",
        ))?;
        let binding = (page, span.object_blocks, span.reference.digest);
        if verified.insert(binding) && blake3::hash(allocation).as_bytes() != &span.reference.digest
        {
            return Err(PoolRuntimeError::CorruptRoot(
                "coalescing source digest differs",
            ));
        }
        let first = page + span.offset;
        let retained = retained_pack_slice(*span, allocation)?;
        let destination = base + include!("named_pack_page_rank.inc");
        set_pack_allocation(span, destination, *blake3::hash(retained).as_bytes());
    }
    // Emit in source order so every retained interval is still contiguous.
    for (page, data) in source.chunks_exact(block).enumerate() {
        if include!("named_pack_page_selected.inc") {
            bytes.extend_from_slice(data);
        }
    }
    Ok(())
}

impl PoolRuntime {
    /// A valid pathname alone does not establish custody after a reboot.
    /// Before finishing recovery or serving an attachment, authenticate the
    /// exact pack ranges named by the selected live and snapshot maps. Do
    /// not scan the backing namespace, read raw payloads, or retain an
    /// inventory proportional to the volume size.
    pub(super) fn verify_selected_named_pack_custody(&self) -> Result<()> {
        if self.root.pack_directory.is_none() {
            return Ok(());
        }
        let pool = &self.pool;
        visit_canonical_semantic_roots(pool, &self.root, |reference| {
            if reference.kind == DatasetRootKind::Volume {
                let root = decode_volume_root(&load_immutable_object(pool, reference)?)?;
                if let Some(map) = root.map_root {
                    visit_volume_map_object_keys(
                        pool, map, root.geometry.map_level(), &mut |_| {}, &mut |span| {
                            if include!("named_pack_open_verify_span.inc") {
                                load_volume_span(pool, span)?;
                            }
                            Ok(())
                        },
                    )?;
                }
            }
            Ok(())
        })?;
        pool.verify_named_pack_directory()?;
        Ok(())
    }

    /// Directory selected by the canonical root, not an auxiliary cache path.
    pub fn named_pack_directory(&self) -> Option<&Path> {
        self.root.pack_directory.as_deref()
    }

    /// Select a local directory for this plain singleton Pool. Once selected,
    /// its path cannot be removed or replaced by an ordinary property edit.
    pub fn configure_named_pack_directory(&mut self, path: &Path) -> Result<()> {
        self.configure_named_pack_directory_with(path, |pool, path| {
            pool.open_named_pack_directory(path)
        })
    }

    /// Configure using the same directory inspected by the live carrier.
    pub fn configure_named_pack_candidate(
        &mut self,
        candidate: NamedPackDirectoryCandidate,
    ) -> Result<()> {
        let path = candidate.path().to_path_buf();
        self.configure_named_pack_directory_with(&path, |pool, _| {
            pool.admit_named_pack_directory(candidate)
        })
    }

    fn configure_named_pack_directory_with(
        &mut self,
        path: &Path,
        admit: impl FnOnce(&mut Pool, &Path) -> tidefs_local_object_store::Result<()>,
    ) -> Result<()> {
        self.check_named_pack_owner()?;
        let path = volume_pack_path(path.as_os_str().as_encoded_bytes())?;
        match &self.root.pack_directory {
            Some(selected) if *selected == path => return Ok(self.pool.verify_named_pack_directory()?),
            Some(_) => return Err(PoolRuntimeError::InvalidVolume("pack directory already selected")),
            None => {}
        }
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        next.pack_directory = Some(path.clone());
        admit(&mut self.pool, &path)?;
        let result = (|| {
            let probe = self.pool.probe_named_pack_directory();
            include!("named_pack_admission.inc");
            self.pool.verify_named_pack_directory()?;
            self.publish_administrative_root(next)
        })();
        if result.is_err() && !self.publication_requires_reopen() {
            self.pool.close_unselected_named_pack_directory();
        }
        result
    }

    /// Retire one exact, unreachable backing pack. Holding the owner keeps
    /// publication and read pin acquisition out of the scan/unlink interval.
    pub fn retire_named_pack(&mut self, key: ObjectKey) -> Result<bool> {
        self.check_named_pack_owner()?;
        if self.root.pack_directory.is_none() {
            return Err(PoolRuntimeError::InvalidVolume("named packs are not configured"));
        }
        if volume_retirement::named_pack_is_reachable(self, key)? {
            return Err(PoolRuntimeError::InvalidVolume("named pack is retained by a selected root or open reader"));
        }
        let current = *blake3::hash(&encode_pool_root(&self.root)).as_bytes();
        Ok(self.pool.retire_unreferenced_named_pack(current, key)?)
    }

    fn check_named_pack_owner(&self) -> Result<()> {
        self.ensure_publishable()?;
        if self.pool.is_read_only() || !self.can_protect_ordinary_root()
            || self.root.replicated_volume.is_some() || self.pending_metadata.is_some()
        {
            return Err(PoolRuntimeError::InvalidVolume(
                "named packs need an eligible writable local singleton Pool with settled metadata",
            ));
        }
        Ok(())
    }
}

impl PoolVolume {
    /// Copy the selected raw allocations of one leaf into one sealed pack and
    /// advance this same live writer. Ordinary snapshots and unrelated pinned
    /// views retain their old graphs. Ordinary named retirement, not the pack
    /// writer, decides when the old raw births can be physically reclaimed.
    pub fn move_named_pack(&mut self, runtime: &mut PoolRuntime, chunk: u64) -> Result<bool> {
        self.move_named_pack_with_ranges(runtime, chunk, false)
    }

    /// Publish separate 4 KiB ranges only for data this move copies.
    /// Both layouts use the same whole-source verification and publisher.
    pub fn move_named_pack_with_ranges(
        &mut self, runtime: &mut PoolRuntime, chunk: u64, page_ranges: bool,
    ) -> Result<bool> {
        let Some(mut spans) = self.named_pack_leaf_for_update(runtime, chunk)? else { return Ok(false); };
        let mut bytes = Vec::new();
        let mut remaining = PACK_BYTES;
        let mut sources = BTreeMap::new();
        let mut placed = BTreeMap::new();
        let mut moved = Vec::new();
        for (index, span) in spans.iter_mut().enumerate() {
            if span.pack_page.is_some() {
                continue;
            }
            let binding = (span.reference.object_key, span.reference.digest, span.object_blocks);
            let allocation = match sources.entry(binding) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    // Read at most one pack's worth of full raw allocations;
                    // shrinking the output must not enlarge the read budget.
                    let count = usize::from(span.object_blocks) * volume_ranges::BLOCK;
                    let Some(left) = include!("named_pack_source_charge.inc") else { continue; };
                    remaining = left;
                    let (payload, receipt) = runtime.pool
                        .get_with_current_receipt(DeviceIoClass::Data, span.reference.object_key)?
                        .ok_or(PoolRuntimeError::CorruptRoot("pack source has no current receipt"))?;
                    if receipt.payload_digest != span.reference.digest {
                        return Err(PoolRuntimeError::CorruptRoot("pack source digest differs"));
                    }
                    entry.insert(check_volume_span_length(*span, payload)?)
                }
            };
            if place_retained_raw_slice(&mut bytes, &mut placed, span, allocation)? {
                moved.push(index);
            }
        }
        if moved.is_empty() {
            return Ok(false);
        }
        let pack = runtime.pool.named_pack_content_key(&bytes);
        if page_ranges {
            // Disjoint source spans cover at most one leaf. A moved span
            // of n blocks becomes exactly n rows; all others are unchanged.
            let mut rows = Vec::new();
            let mut moves = moved.into_iter().peekable();
            for (index, span) in spans.into_iter().enumerate() {
                if moves.next_if_eq(&index).is_some() {
                    append_named_pack_pages(&mut rows, span, pack, &bytes)?;
                } else {
                    rows.push(span);
                }
            }
            spans = rows;
        } else {
            for index in moved {
                spans[index].reference.object_key = pack;
            }
        }
        self.publish_named_pack(runtime, chunk, &spans, &bytes, pack)?;
        Ok(true)
    }

    /// Coalesce the packed spans of one chunk without changing its logical
    /// ranges. Return exact former keys as retirement candidates, not as
    /// permission to remove them: independently retained views may still
    /// name them. Raw spans and holes are untouched.
    pub fn coalesce_named_packs(&mut self, runtime: &mut PoolRuntime, chunk: u64) -> Result<Vec<ObjectKey>> {
        let Some(base) = self.named_pack_leaf_for_update(runtime, chunk)? else { return Ok(Vec::new()); };
        let ranked = ranked_pack_sources(&base);
        let first = fitting_pack_sources(&ranked);
        if first.is_empty() {
            return Ok(Vec::new());
        }
        // If a pair cannot fit and the first pack would not shrink, try
        // later singletons from the same bounded source window. A source
        // is never read twice, and a multi-pack turn does not try a suffix.
        let singleton = first.len() == 1;
        let fallback = ranked
            .iter()
            .skip(first.len())
            .take_while(|&&(count, _, _)| include!("named_pack_singleton_fits.inc"))
            .filter(|_| singleton)
            .map(|&(_, key, mask)| BTreeMap::from([(key, mask)]));
        for candidates in std::iter::once(first).chain(fallback) {
            let mut spans = base.clone();
            let mut bytes = Vec::new();
            let mut smallest = None;
            for (&key, &mask) in &candidates {
                let begin = bytes.len();
                let source = runtime.pool.read_complete_named_pack(key)?;
                append_compacted_pack(&mut bytes, &mut spans, key, mask, &source)?;
                let retained = bytes.len() - begin;
                if retained < source.len()
                    && smallest.is_none_or(|(size, _, _)| retained < size)
                {
                    smallest = Some((retained, key, begin));
                }
            }
            if candidates.len() == 1 && smallest.is_none() {
                continue;
            }
            let pack = runtime.pool.named_pack_content_key(&bytes);
            let retired = candidates
                .keys()
                .copied()
                .filter(|&key| key != pack)
                .collect::<Vec<_>>();
            if retired.is_empty() {
                return Ok(retired);
            }
            for span in &mut spans {
                if include!("named_pack_retarget_selected.inc") {
                    span.reference.object_key = pack;
                }
            }
            match self.publish_named_pack(runtime, chunk, &spans, &bytes, pack) {
                Ok(()) => return Ok(retired),
                Err(error) if include!("named_pack_retry_unnamed_pressure.inc") => {
                    let Some((size, source, begin)) = smallest else { return Err(error); };
                    let retained = &bytes[begin..begin + size];
                    let destination = runtime.pool.named_pack_content_key(retained);
                    if destination == source {
                        return Err(error);
                    }
                    // The failed attempt installed no name and did not start
                    // publishing. Reuse its authenticated bytes and bindings;
                    // do not reread any of the at most four source packs.
                    let first_page = (begin / volume_ranges::BLOCK) as u16;
                    for (span, prior) in spans.iter_mut().zip(&base) {
                        if prior.pack_page.is_some() && prior.reference.object_key == source {
                            span.pack_page = span.pack_page.map(|page| page - first_page);
                            span.reference.object_key = destination;
                        } else {
                            *span = *prior;
                        }
                    }
                    self.publish_named_pack(runtime, chunk, &spans, retained, destination)?;
                    return Ok(vec![source]);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Vec::new())
    }

    fn named_pack_leaf_for_update(&self, runtime: &PoolRuntime, chunk: u64) -> Result<Option<Vec<volume_ranges::Span>>> {
        runtime.check_named_pack_owner()?;
        self.claim.check_owner(runtime, self.dataset_id)?;
        self.check_flush_predecessor(runtime, false)?;
        let (path, ..) = runtime.root.catalog.get_by_id(&self.dataset_id)
            .ok_or(PoolRuntimeError::StaleVolumeHandle(self.dataset_id))?;
        if runtime.root.pack_directory.is_none()
            || volume_read_only_from_catalog(&runtime.root.catalog, &path)?
            || !self.dirty_ranges.is_empty()
        {
            return Err(PoolRuntimeError::InvalidVolume("pack placement requires a configured clean writable volume"));
        }
        if chunk >= self.root.geometry.chunk_count() {
            return Err(PoolRuntimeError::Bounds);
        }
        let map_level = self.root.geometry.map_level();
        let Some(leaf) = lookup_volume_map(&runtime.pool, self.root.map_root, map_level, chunk)? else {
            return Ok(None);
        };
        Ok(Some(volume_leaf_spans(&runtime.pool, leaf)?))
    }

    fn publish_named_pack(
        &mut self, runtime: &mut PoolRuntime, chunk: u64, spans: &[volume_ranges::Span],
        bytes: &[u8], pack: ObjectKey,
    ) -> Result<()> {
        let mut objects = Vec::new();
        let leaf = prepare_volume_leaf(self.dataset_id, spans, &mut objects);
        let map = prepare_volume_map(
            &mut VolumeMapSource::Guarded(&runtime.pool), self.dataset_id,
            self.root.map_root, self.root.geometry.map_level(), &[(chunk, leaf)], &mut objects,
        )?;
        let EncodedVolumeRoot { root, reference, bytes: root_bytes } =
            self.encode_successor(next_generation(self.root.generation)?, map);
        objects.push((reference.object_key, root_bytes));
        let entries = objects.iter().map(|(key, payload)| (*key, payload.as_slice())).collect::<Vec<_>>();
        let next = runtime.next_dataset_root(reference)?;
        runtime.validate_root_publication(&next)?;
        let credit = runtime.held_administrative_payload_bytes()?;
        #[cfg(feature = "root-sync-fault")]
        let fixture = runtime.root.pack_directory.as_ref().unwrap().parent().unwrap().to_owned();
        let mut secure = |pool: &Pool| {
            let prepared = pool.prepare_named_pack(bytes)?;
            if prepared.key() != pack {
                return Err(StoreError::InvalidOptions { reason: "funded pack key changed" });
            }
            #[cfg(feature = "root-sync-fault")]
            if std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("staged") {
                println!("NAMED-PACK-STAGED {pack}");
                loop { std::thread::park(); }
            }
            #[cfg(feature = "root-sync-fault")]
            if std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("pack-publication") {
                let fixture = fixture.as_path();
                if !fixture.join("publication-resume").exists() {
                    std::fs::write(fixture.join("publication-prepared"), pack.to_string()).unwrap();
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                    while !fixture.join("publication-resume").exists() {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
            }
            pool.secure_prepared_named_pack(&prepared)?;
            // The isolated Linux crash carrier pauses at the actual raw selector
            // I/O; armed only after successful pack preparation and validation.
            #[cfg(feature = "root-sync-fault")]
            if std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("selector") {
                println!("NAMED-PACK-SUCCESSOR {}:{pack}", reference.object_key);
                std::fs::File::create("/arm").expect("arm isolated selector crash test");
            }
            Ok(())
        };
        #[cfg(feature = "root-sync-fault")]
        let inject_uncertain = std::env::var("TIDEFS_TEST_NAMED_PACK_CUT").as_deref() == Ok("uncertain");
        #[cfg(feature = "root-sync-fault")]
        if inject_uncertain {
            println!("NAMED-PACK-SUCCESSOR {}:{pack}", reference.object_key);
            runtime.fail_next_root_sync_for_test(std::io::Error::other("injected pack publication completion failure"));
        }
        let published = runtime.publish_funded_root(next, &entries, Some(credit), Some(&mut secure));
        #[cfg(feature = "root-sync-fault")]
        if inject_uncertain {
            runtime.next_root_sync_failure = None;
        }
        published?;
        self.root = root;
        self.committed_reference = reference;
        self.read_pin.advance(reference);
        Ok(())
    }
}

fn append_named_pack_pages(
    rows: &mut Vec<volume_ranges::Span>, span: volume_ranges::Span, pack: ObjectKey, bytes: &[u8],
) -> Result<()> {
    const BLOCK: usize = volume_ranges::BLOCK;
    let first = span.pack_page.ok_or(PoolRuntimeError::CorruptRoot("moved span has no pack page"))?;
    for delta in 0..span.count {
        let page = u16::try_from(include!("named_pack_page_index.inc"))
            .map_err(|_| PoolRuntimeError::CorruptRoot("moved page exceeds the pack index"))?;
        let start = usize::from(page) * BLOCK;
        let payload = bytes.get(start..start + BLOCK)
            .ok_or(PoolRuntimeError::CorruptRoot("moved page exceeds the pack bytes"))?;
        rows.push(volume_ranges::Span {
            start: span.start + delta, count: 1, offset: 0, object_blocks: 1, pack_page: Some(page),
            reference: ImmutableObjectRef { object_key: pack, digest: *blake3::hash(payload).as_bytes() },
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn coalescing_preserves_a_pack_named_by_a_snapshot_and_old_reader() {
        let Some(mount) = std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT") else {
            eprintln!("skipped: supply a mounted fs-verity filesystem");
            return;
        };
        let dir = tempfile::tempdir_in(mount).unwrap();
        let packs = tempfile::tempdir_in(dir.path()).unwrap();
        std::fs::set_permissions(packs.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "volume", 11);
        owner.configure_named_pack_directory(packs.path()).unwrap();
        let mut writer = owner.open_volume("volume").unwrap();
        let packed = (0..16).flat_map(|page| vec![0x40 + page; 4096]).collect::<Vec<u8>>();
        writer.write_blocks(&owner, 0, &packed).unwrap();
        writer.flush(&mut owner).unwrap();
        assert!(writer.move_named_pack(&mut owner, 0).unwrap());
        // A snapshot advances the source generation. Set it up before
        // claiming the continuously open writer used by the cleaning turn.
        let reader = writer;
        owner.create_volume_snapshot("volume@packed").unwrap();
        let mut writer = owner.open_volume_export("volume").unwrap();
        let old = owner.pool.named_pack_content_key(&packed);
        let fresh = vec![0xc7; 8 * 4096];
        writer.write_blocks(&owner, 0, &fresh).unwrap();
        writer.flush(&mut owner).unwrap();
        assert_eq!(writer.coalesce_named_packs(&mut owner, 0).unwrap(), [old]);
        assert!(writer.coalesce_named_packs(&mut owner, 0).unwrap().is_empty());
        assert_eq!(writer.read_blocks(&owner, 0, 8).unwrap(), fresh);
        assert_eq!(writer.read_blocks(&owner, 8, 8).unwrap(), packed[8 * 4096..]);
        assert_eq!(reader.read_blocks(&owner, 0, 16).unwrap(), packed);
        assert!(owner.retire_named_pack(old).is_err());
        drop(reader);
        // The snapshot by itself still prevents physical retirement.
        assert!(owner.retire_named_pack(old).is_err());
        let pack = packs.path().join(".selected").join(old.to_string());
        assert_eq!(std::fs::read(pack).unwrap(), packed);
    }

    #[test]
    fn detached_pack_reader_blocks_retirement_until_its_last_pin_closes() {
        let Some(mount) = std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT") else {
            eprintln!("skipped: supply a mounted fs-verity filesystem");
            return;
        };
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir_in(mount).unwrap();
        let packs = tempfile::tempdir_in(dir.path()).unwrap();
        std::fs::set_permissions(packs.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "volume", 11);
        owner.configure_named_pack_directory(packs.path()).unwrap();
        let mut writer = owner.open_volume_export("volume").unwrap();
        let packed = vec![0x5d; 16 * 4096];
        let newer = vec![0xe1; 16 * 4096];
        writer.write_blocks(&owner, 0, &packed).unwrap();
        writer.flush(&mut owner).unwrap();
        assert!(writer.move_named_pack(&mut owner, 0).unwrap());
        let key = owner.pool.named_pack_content_key(&packed);
        let staging = packs.path().join(key.to_string());
        let custody = packs.path().join(".selected").join(key.to_string());
        let reader = owner.open_volume("volume").unwrap();
        writer.write_blocks(&owner, 0, &newer).unwrap();
        writer.flush(&mut owner).unwrap();
        assert!(matches!(owner.retire_named_pack(key), Err(PoolRuntimeError::InvalidVolume(
            "named pack is retained by a selected root or open reader",
        ))));
        assert_eq!(std::fs::metadata(&custody).unwrap().nlink(), 2);
        assert_eq!(reader.read_blocks(&owner, 0, 16).unwrap(), packed);
        drop(reader);
        // If a non-cooperating operator substituted the staging name before
        // this call, never delete either object based on the name alone.
        let kept = packs.path().join("kept-original");
        std::fs::rename(&staging, &kept).unwrap();
        std::fs::write(&staging, &newer).unwrap();
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(owner.retire_named_pack(key).is_err());
        assert_eq!(std::fs::read(&staging).unwrap(), newer);
        assert_eq!(std::fs::read(&custody).unwrap(), packed);
        std::fs::rename(&kept, &staging).unwrap();
        assert!(owner.retire_named_pack(key).unwrap());
        assert!(!staging.exists() && !custody.exists());
        assert!(!owner.retire_named_pack(key).unwrap());
        assert_eq!(writer.read_blocks(&owner, 0, 16).unwrap(), newer);
    }

    // The test runner supplies a private directory on mounted, fs-verity
    // enabled ext4. tmpfs and an unqualified host root are not substitutes.
    #[test]
    fn selected_pack_reads_live_and_cold_without_falling_back() {
        let Some(mount) = std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT") else {
            eprintln!("skipped: supply a mounted fs-verity filesystem");
            return;
        };
        let dir = tempfile::tempdir_in(mount).unwrap();
        let packs = tempfile::tempdir_in(dir.path()).unwrap();
        std::fs::set_permissions(packs.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let media = dir.path().join("device.img");
        let mut owner = crate::tests::runtime(dir.path());
        let id = crate::tests::create_volume(&mut owner, "volume", 11);
        let mut writer = owner.open_volume("volume").unwrap();
        let old = vec![0x21; 16 * 4096];
        let live = vec![0x4e; 16 * 4096];
        writer.write_blocks(&owner, 0, &old).unwrap();
        writer.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("volume@old").unwrap();
        let pinned = owner.open_volume("volume").unwrap();
        drop(writer);
        let mut writer = owner.open_volume_export("volume").unwrap();
        writer.write_blocks(&owner, 0, &live).unwrap();
        writer.flush(&mut owner).unwrap();
        let before = *owner.dataset_root(id).unwrap();
        owner.configure_named_pack_directory(packs.path()).unwrap();
        assert!(writer.move_named_pack(&mut owner, 0).unwrap());
        assert_ne!(*owner.dataset_root(id).unwrap(), before);
        assert!(!writer.move_named_pack(&mut owner, 0).unwrap());
        assert_eq!(writer.read_blocks(&owner, 0, 16).unwrap(), live);
        assert_eq!(pinned.read_blocks(&owner, 0, 16).unwrap(), old);
        let pack = std::fs::read_dir(packs.path().join(".selected")).unwrap().next().unwrap().unwrap().path();
        let hidden = packs.path().join("withheld");
        std::fs::rename(&pack, &hidden).unwrap();
        assert!(writer.read_blocks(&owner, 0, 16).is_err());
        assert_eq!(pinned.read_blocks(&owner, 0, 16).unwrap(), old);
        std::fs::rename(&hidden, &pack).unwrap();
        writer.write_blocks(&owner, 1, &[0x35; 4096]).unwrap();
        writer.flush(&mut owner).unwrap();
        let mut expected = live;
        expected[4096..8192].fill(0x35);
        assert_eq!(writer.read_blocks(&owner, 0, 16).unwrap(), expected);
        drop(pinned);
        drop(writer);
        drop(owner);
        let cold = PoolRuntime::open_block_devices_read_only(
            dir.path(), &[media], "tank", PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        assert_eq!(cold.open_volume("volume").unwrap().read_blocks(&cold, 0, 16).unwrap(), expected);
        let (_, _, snapshot) = cold.open_volume_snapshot("volume@old").unwrap();
        let root = decode_volume_root(&load_immutable_object(&cold.pool, snapshot.source_reference).unwrap()).unwrap();
        let leaf = lookup_volume_map(&cold.pool, root.map_root, root.geometry.map_level(), 0).unwrap().unwrap();
        let mut actual = vec![0; old.len()];
        read_volume_spans(&cold.pool, &volume_leaf_spans(&cold.pool, leaf).unwrap(), 0, &mut actual).unwrap();
        assert_eq!(actual, old);
    }

    #[test]
    #[ignore = "requires mounted fs-verity and a fixed-capacity raw member"]
    fn selected_packs_can_retire_raw_payload_births_at_pressure() {
        use volume_ranges::{BLOCK, BLOCKS, PAYLOAD_BLOCKS};
        let mount = std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT").expect("mounted fs-verity ext4");
        let dir = tempfile::tempdir_in(mount).unwrap();
        let packs = tempfile::tempdir_in(dir.path()).unwrap();
        std::fs::set_permissions(packs.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let media = dir.path().join("member.img");
        std::fs::File::create(&media).unwrap().set_len(16 * 1024 * 1024).unwrap();
        let members = [media];
        let mut owner = PoolRuntime::open_block_devices(
            dir.path(), &members, "tank", PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        let id = DatasetId::from_bytes([61; 16]);
        owner.create_volume(
            "vol", id, 256 * VOLUME_CHUNK_SIZE as u64, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut initial = owner.open_volume("vol").unwrap();
        initial.write_blocks(&owner, 0, &[0x79; BLOCK]).unwrap();
        initial.flush(&mut owner).unwrap();
        drop(initial);
        owner.create_volume_snapshot("vol@first").unwrap();
        owner.configure_named_pack_directory(packs.path()).unwrap();
        let mut writer = owner.open_volume_export("vol").unwrap();
        let raw_location = |owner: &PoolRuntime, writer: &PoolVolume, chunk| {
            let leaf = lookup_volume_map(&owner.pool, writer.root.map_root, writer.root.geometry.map_level(), chunk).unwrap().unwrap();
            let span = volume_leaf_spans(&owner.pool, leaf).unwrap()[0];
            assert!(span.pack_page.is_none());
            let key = span.reference.object_key;
            (key, owner.pool.raw_primary_store().location_of(key).unwrap())
        };
        let mut victims = Vec::new();
        for chunk in 1..=64u64 {
            writer.write_blocks(&owner, chunk * u64::from(BLOCKS), &vec![chunk as u8; PAYLOAD_BLOCKS * BLOCK]).unwrap();
            writer.flush(&mut owner).unwrap();
            victims.push(raw_location(&owner, &writer, chunk));
        }
        for chunk in 1..=64u64 {
            assert!(writer.move_named_pack(&mut owner, chunk).unwrap());
        }
        for chunk in 65..256u64 {
            owner.checkpoint_standalone_raw_retirement().unwrap();
            let block = chunk * u64::from(BLOCKS);
            let data = vec![chunk as u8; PAYLOAD_BLOCKS * BLOCK];
            match writer.write_blocks(&owner, block, &data) {
                Err(PoolRuntimeError::PhysicalNoSpace { .. }) => break,
                other => other.unwrap(),
            }
            writer.flush(&mut owner).unwrap();
            let (_, fresh) = raw_location(&owner, &writer, chunk);
            if let Some((old, prior)) = victims.iter().find(|(old, prior)| {
                owner.pool.raw_retirement_slots_empty(*old)
                    && fresh.payload_offset < prior.payload_offset + prior.payload_len
                    && prior.payload_offset < fresh.payload_offset + fresh.payload_len
            }) {
                eprintln!("chunk {chunk}: retired {old} at {} and filled that range at {}", prior.payload_offset, fresh.payload_offset);
                assert_eq!(writer.read_blocks(&owner, 0, 1).unwrap(), [0x79; BLOCK]);
                for sample in 1..=chunk {
                    let expected = vec![sample as u8; PAYLOAD_BLOCKS * BLOCK];
                    assert_eq!(writer.read_blocks(&owner, sample * u64::from(BLOCKS), PAYLOAD_BLOCKS as u64).unwrap(), expected);
                }
                return;
            }
        }
        let absent = victims.iter().filter(|(key, _)| owner.pool.raw_retirement_slots_empty(*key)).count();
        panic!("none of {absent}/{} retired pack sources was reused; raw pressure {:?}", victims.len(), owner.pool.raw_member_next_records());
    }
}
