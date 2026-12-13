// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded directory for disposable Pool-owned body selection.
use super::*;

const MAGIC: &[u8; 8] = b"TFSBMAP1";
const FILE_MAGIC: &[u8; 8] = b"TFSBFL02";
const GROUPED_FILE_MAGIC: &[u8; 8] = b"TFSBFL03";
const LEGACY_SLOTS: u16 = 32;
const ROW: usize = 97;
const HEADER: usize = 8 + 16 + 16 + 8 + 8 + 4 + 2 + 2;

fn invalid() -> PoolRuntimeError {
    PoolRuntimeError::CorruptRoot("invalid selected detached allocation page")
}

pub(super) fn page_key(digest: &[u8; 32]) -> ObjectKey {
    ObjectKey::from_name([b"tidefs:detached-allocation-page:v1\0".as_slice(), digest].concat())
}

use tidefs_local_object_store::pool::{DetachedBody as Body, PrepublicationLeaf, MAX_DETACHED_BODY, slots_in_detached_range};

mod directory;
pub(super) use directory::Directory;

pub(super) fn load_checked(pool: &Pool, digest: [u8; 32]) -> Result<Vec<u8>> {
    let (bytes, receipt) = pool.get_with_current_receipt(DeviceIoClass::Data, page_key(&digest))?
        .ok_or_else(invalid)?;
    if receipt.payload_digest != digest || blake3::hash(&bytes).as_bytes() != &digest { return Err(invalid()); }
    Ok(bytes)
}

pub(super) fn allocation_keys(pool: &Pool, digest: [u8; 32]) -> Result<Vec<ObjectKey>> {
    let bytes = load_checked(pool, digest)?;
    let mut keys = directory::group_keys(pool, &bytes)?;
    keys.push(page_key(&digest));
    Ok(keys)
}

pub(super) use directory::group_keys;

fn read_body(body: Body, pool: &Pool) -> Result<Vec<u8>> {
    Ok(pool.trial_read_body(body.slot, body.birth, body.key, body.len, body.sum, &body.digest)?)
}

#[derive(Debug)]
pub(super) struct Page {
    file: bool,
    pool: [u8; 16],
    member: [u8; 16],
    range: std::ops::Range<u64>,
    pub(super) slots: u16,
    live: BTreeMap<u64, Body>,
    retained: BTreeMap<u64, Body>,
}

impl Page {
    fn empty(pool: &Pool) -> Result<Self> {
        let (member, range) = pool.trial_body_group()?.ok_or_else(invalid)?;
        let slots = slots_in_detached_range(&range).ok_or_else(invalid)?;
        Ok(Self { file: false, pool: pool.pool_guid(), member, range, slots, live: BTreeMap::new(), retained: BTreeMap::new() })
    }

    fn occupied(&self) -> Result<BTreeMap<u16, Body>> {
        let mut slots = BTreeMap::new();
        let mut births = BTreeMap::new();
        for &body in self.live.values().chain(self.retained.values()) {
            if body.slot >= self.slots || !(1..=MAX_DETACHED_BODY as u64).contains(&body.len) || body.birth == 0
                || slots.insert(body.slot, body).is_some_and(|prior| prior != body)
                || births.insert(body.birth, body.slot).is_some_and(|prior| prior != body.slot)
            {
                return Err(invalid());
            }
        }
        Ok(slots)
    }

    fn encode(&self) -> Result<Vec<u8>> {
        let occupied = self.occupied()?;
        let wide = self.slots != LEGACY_SLOTS;
        if wide && !self.file { return Err(invalid()); }
        let row = ROW + usize::from(wide);
        let mut bytes = Vec::with_capacity(HEADER + row * (self.live.len() + self.retained.len()));
        bytes.extend_from_slice(if wide { GROUPED_FILE_MAGIC } else if self.file { FILE_MAGIC } else { MAGIC });
        bytes.extend_from_slice(&self.pool);
        bytes.extend_from_slice(&self.member);
        bytes.extend_from_slice(&self.range.start.to_le_bytes());
        bytes.extend_from_slice(&self.range.end.to_le_bytes());
        let used = if wide { occupied.len() as u32 } else { legacy_slot_mask(&occupied) };
        bytes.extend_from_slice(&used.to_le_bytes());
        for map in [&self.live, &self.retained] {
            bytes.extend_from_slice(&(map.len() as u16).to_le_bytes());
        }
        for (&logical, body) in self.live.iter().chain(self.retained.iter()) {
            for field in [logical, body.birth, body.len, body.sum] {
                bytes.extend_from_slice(&field.to_le_bytes());
            }
            if wide { bytes.extend_from_slice(&body.slot.to_le_bytes()); }
            else { bytes.push(body.slot as u8); }
            bytes.extend_from_slice(body.key.as_bytes());
            bytes.extend_from_slice(&body.digest);
        }
        Ok(bytes)
    }

    pub(super) fn load(pool: &Pool, digest: [u8; 32]) -> Result<(Self, Option<Directory>)> {
        let bytes = load_checked(pool, digest)?;
        if bytes.starts_with(directory::MAGIC) {
            let (directory, page) = Directory::decode(pool, digest, &bytes)?;
            return Ok((page, Some(directory)));
        }
        Ok((Self::decode(pool, &bytes)?, None))
    }

    fn decode(pool: &Pool, bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER { return Err(invalid()); }
        let (file, wide) = match &bytes[..8] {
            magic if magic == MAGIC => (false, false),
            magic if magic == FILE_MAGIC => (true, false),
            magic if magic == GROUPED_FILE_MAGIC => (true, true),
            _ => return Err(invalid()),
        };
        let row = ROW + usize::from(wide);
        let mut at = MAGIC.len();
        let saved_pool = take_array(bytes, &mut at)?;
        let member = take_array(bytes, &mut at)?;
        let range = take_u64(bytes, &mut at)?..take_u64(bytes, &mut at)?;
        let used = take_u32(bytes, &mut at)?;
        let counts = [take_u16(bytes, &mut at)?, take_u16(bytes, &mut at)?];
        let mut page = Self::empty(pool)?;
        page.file = file;
        if page.pool != saved_pool || page.member != member || page.range != range
            || wide != (page.slots != LEGACY_SLOTS)
            || counts.iter().any(|&count| count > page.slots)
            || bytes.len() != HEADER + row * (usize::from(counts[0]) + usize::from(counts[1]))
        {
            return Err(invalid());
        }
        for (map, count) in [&mut page.live, &mut page.retained].into_iter().zip(counts) {
            for _ in 0..count {
                let logical = take_u64(bytes, &mut at)?;
                let birth = take_u64(bytes, &mut at)?;
                let len = take_u64(bytes, &mut at)?;
                let sum = take_u64(bytes, &mut at)?;
                let slot = if wide { take_u16(bytes, &mut at)? }
                    else { u16::from(take_array::<1>(bytes, &mut at)?[0]) };
                let key = ObjectKey::from_bytes32(take_array(bytes, &mut at)?);
                let digest = take_array(bytes, &mut at)?;
                if map.last_key_value().is_some_and(|(&prior, _)| prior >= logical) {
                    return Err(invalid());
                }
                map.insert(logical, Body { slot, birth, len, sum, key, digest });
            }
        }
        let occupied = page.occupied()?;
        let expected = if wide { occupied.len() as u32 } else { legacy_slot_mask(&occupied) };
        if used != expected { return Err(invalid()); }
        Ok(page)
    }

    pub(super) fn file_bodies(&self) -> Result<Option<BTreeMap<ObjectKey, Body>>> {
        if !self.file {
            return Ok(None);
        }
        let mut bodies = BTreeMap::new();
        for (slot, &body) in self.live.iter().chain(self.retained.iter()) {
            if *slot != u64::from(body.slot) || body.file_leaf().generation == body.birth
                || bodies.insert(body.key, body).is_some_and(|seen| seen != body)
            {
                return Err(invalid());
            }
        }
        Ok(Some(bodies))
    }

    pub(super) fn verify_bodies(&self, pool: &Pool) -> Result<()> {
        for body in self.occupied()?.into_values() {
            read_body(body, pool)?;
        }
        Ok(())
    }
}

fn legacy_slot_mask(occupied: &BTreeMap<u16, Body>) -> u32 {
    occupied.keys().fold(0, |mask, &slot| mask | (1 << slot))
}

/// The private carrier edits one logical block or retains/releases one view.
/// No public CLI consumer exists for this format trial.
#[derive(Clone, Copy, Debug)]
pub enum AllocationTrialEdit<'a> {
    Write { block: u64, bytes: &'a [u8] },
    Trim { block: u64 },
    Retain,
    Release,
}

impl PoolRuntime {
    /// Exact sources still reachable after applying these staged catalog and
    /// root edits. A newly staged snapshot comes from its proposed bytes,
    /// not from the predecessor's on-media snapshot descriptor.
    pub fn trial_filesystem_snapshot_sources(
        &self,
        dataset: DatasetId,
        updates: &[DatasetRootUpdate<'_>],
    ) -> Result<Vec<DatasetRootRef>> {
        let (next, entries) = self.next_metadata_with_roots_and_reclaim(updates, None)?;
        let mut sources = Vec::new();
        let mut inspected = 0;
        for reference in next.dataset_roots.values().filter(|r| r.kind == DatasetRootKind::Snapshot) {
            inspected += 1;
            if inspected > 16 {
                return Err(PoolRuntimeError::InvalidFilesystem("detached trial snapshot bound exceeded"));
            }
            let root = match entries.iter().find(|(key, _)| *key == reference.object_key) {
                Some((_, bytes)) => decode_snapshot_root(bytes)?,
                None => self.load_snapshot_root(reference.dataset_id)?,
            };
            if root.snapshot_generation != reference.semantic_generation {
                return Err(invalid());
            }
            let source = root.source_reference;
            if source.dataset_id == dataset {
                if source.kind != DatasetRootKind::Filesystem {
                    return Err(invalid());
                }
                if !sources.contains(&source) {
                    sources.push(source);
                }
            }
        }
        Ok(sources)
    }

    pub fn trial_enable_filesystem_allocation(&mut self, slots: u16) -> Result<()> {
        self.ensure_writable_owner("enable detached file trial")?;
        if !self.can_protect_ordinary_root() || self.root.allocation_page.is_some()
            || self.root.replicated_volume.is_some() || self.root.pack_directory.is_some()
            || self.root.dataset_roots.len() != 1 || !self.root.dataset_roots
                .get(&ROOT_DATASET_ID).is_some_and(|r| r.kind == DatasetRootKind::Filesystem)
            || self.pending_metadata.is_some() || self.pending_payload.total() != 0
        {
            return Err(invalid());
        }
        Ok(self.pool.trial_enable_detached_file(slots)?)
    }

    pub fn trial_can_edit_live_allocation(&self, updates: &[DatasetRootUpdate<'_>]) -> bool {
        let Some((source, digest, epoch)) = self.allocation_live_base else { return false; };
        // Imported, alternate, and snapshot-composed roots take the complete
        // projection. A staged catalog or added root also invalidates the cut.
        self.allocation_directory.is_some() && self.root.allocation_page == Some(digest)
            && self.root.dataset_roots.len() == 1 && self.root.dataset_roots.get(&ROOT_DATASET_ID) == Some(&source)
            && self.pool.placement_epoch() == epoch && self.pending_metadata.is_none()
            && matches!(updates, [update] if update.dataset_id == ROOT_DATASET_ID && update.kind == DatasetRootKind::Filesystem)
    }

    pub fn trial_publish_filesystem_allocation(
        &mut self,
        updates: &[DatasetRootUpdate<'_>],
        reclaim: Option<FilesystemReclaimQueueUpdate<'_>>,
        entries: &[(ObjectKey, Vec<u8>)],
        live: &BTreeSet<ObjectKey>,
        retained: &BTreeSet<ObjectKey>,
        affected: Option<&BTreeSet<ObjectKey>>,
    ) -> Result<()> {
        self.pool.trial_check_detached_file_writer()?;
        let (mut next, mut deps) = self.next_metadata_with_roots_and_reclaim(updates, reclaim)?;
        if !self.can_protect_ordinary_root() || !self.pool.trial_detached_file_enabled()
            || next.dataset_roots.values().any(|r| r.kind != DatasetRootKind::Snapshot
                && (r.dataset_id != ROOT_DATASET_ID || r.kind != DatasetRootKind::Filesystem))
            || !updates.iter().any(|r| r.dataset_id == ROOT_DATASET_ID && r.kind == DatasetRootKind::Filesystem)
        {
            return Err(invalid());
        }
        let mut page = Page::empty(&self.pool)?;
        page.file = true;
        let mut body_edits = BTreeMap::new();
        let mut selected = None;
        let (mut directory, digest, allocations) = if let Some(affected) = affected {
            if !self.trial_can_edit_live_allocation(updates) || !retained.is_empty()
                || !live.is_subset(affected) || self.pool.trial_pending_file_bodies().any(|body| !affected.contains(&body.key))
            { return Err(invalid()); }
            let mut rows = Vec::with_capacity(affected.len());
            for &key in affected {
                let body = self.pool.trial_file_body(key).ok_or_else(invalid)?;
                let keep = live.contains(&key);
                body_edits.insert(key, keep);
                rows.push((body, keep));
            }
            let (directory, digest, entries) = self.allocation_directory.as_ref().ok_or_else(invalid)?
                .prepare_live_edits(&self.pool, &page, self.root.allocation_page.ok_or_else(invalid)?, &rows)?;
            (Some(directory), digest, entries)
        } else {
            for body in self.pool.trial_file_bodies() {
                if live.contains(&body.key) { page.live.insert(u64::from(body.slot), body); }
                if retained.contains(&body.key) { page.retained.insert(u64::from(body.slot), body); }
            }
            if page.live.len() != live.len() || page.retained.len() != retained.len() { return Err(invalid()); }
            selected = page.file_bodies()?;
            if page.slots > LEGACY_SLOTS {
                let (directory, digest, entries) = Directory::prepare(&self.pool, &page,
                    self.allocation_directory.as_ref(), self.root.allocation_page)?;
                (Some(directory), digest, entries)
            } else {
                let bytes = page.encode()?;
                let digest = *blake3::hash(&bytes).as_bytes();
                (None, digest, vec![(page_key(&digest), bytes)])
            }
        };
        next.allocation_page = Some(digest);
        let live_base = (next.dataset_roots.len() == 1).then(|| next.dataset_roots[&ROOT_DATASET_ID]);
        deps.extend(entries.iter().chain(&allocations).map(|(key, bytes)| (*key, bytes.as_slice())));
        self.validate_root_publication(&next)?;
        let floor = next.file_reservations.total.max(self.root.file_reservations.total);
        let credit = self.held_payload_with_grants(floor)?;
        self.publish_root_with_required_dependencies(next, &deps, Some(credit))?;
        if let Some(selected) = selected {
            self.pool.trial_select_file_bodies(page.slots, selected);
        } else {
            self.pool.trial_apply_file_body_edits(&body_edits);
        }
        if let Some(directory) = &mut directory { directory.selected(&self.pool, digest, &allocations); }
        self.allocation_directory = directory;
        self.allocation_live_base = live_base.map(|source| (source, digest, self.pool.placement_epoch()));
        self.pending_metadata = None;
        Ok(())
    }

    pub fn trial_filesystem_allocation_rows(&self) -> BTreeMap<ObjectKey, PrepublicationLeaf> {
        self.pool.trial_file_bodies().map(|body| (body.key, body.file_leaf())).collect()
    }

    /// Publish mapping and allocation together through the real Pool selector.
    /// This synchronous trial holds the owner; it delegates no member custody.
    pub fn edit_allocation_trial(&mut self, edit: AllocationTrialEdit<'_>) -> Result<()> {
        self.ensure_writable_owner("edit detached allocation group")?;
        if self.pool.is_read_only() || self.external_mutation_deadline.is_some()
            || self.pending_metadata.is_some() || self.root.pack_directory.is_some()
            || self.root.replicated_volume.is_some() || self.root.generation == 0
            || self.pending_payload.total() != 0 {
            return Err(invalid());
        }
        if let AllocationTrialEdit::Write { bytes, .. } = edit {
            if !(1..=4096).contains(&bytes.len()) { return Err(PoolRuntimeError::Bounds); }
        }
        let generation = next_generation(self.root.generation)?;
        if let Err(error) = self.pool.trial_verify_allocation_selectors() {
            self.publication_requires_reopen = true;
            return Err(error.into());
        }
        let mut page = if let Some(digest) = self.root.allocation_page {
            Page::load(&self.pool, digest)?.0
        } else {
            if !matches!(edit, AllocationTrialEdit::Write { .. }) { return Err(invalid()); }
            self.pool.trial_reserve_body_group(LEGACY_SLOTS)?;
            Page::empty(&self.pool)?
        };
        if page.file { return Err(invalid()); }
        match edit {
            AllocationTrialEdit::Write { block, bytes } => {
                let occupied = page.occupied()?;
                let slot = (0..page.slots).find(|slot| !occupied.contains_key(slot)).ok_or(StoreError::NoSpace)?;
                let digest = *blake3::hash(bytes).as_bytes();
                let mut identity = blake3::Hasher::new_derive_key("TideFS detached trial body v1");
                identity.update(&page.pool);
                identity.update(&block.to_le_bytes());
                identity.update(&digest);
                let key = ObjectKey::from_bytes32(*identity.finalize().as_bytes());
                let (birth, sum) = self.pool.trial_write_body(slot, key, bytes)?;
                page.live.insert(block, Body { slot, birth, len: bytes.len() as u64, sum, key, digest });
            }
            AllocationTrialEdit::Trim { block } => { page.live.remove(&block); }
            AllocationTrialEdit::Retain => {
                if !page.retained.is_empty() || page.live.is_empty() { return Err(invalid()); }
                page.retained.clone_from(&page.live);
            }
            AllocationTrialEdit::Release => { page.retained.clear(); }
        }
        let bytes = page.encode()?;
        let digest = *blake3::hash(&bytes).as_bytes();
        let mut next = self.root.clone();
        next.generation = generation;
        next.allocation_page = Some(digest);
        self.validate_root_publication(&next)?;
        let credit = self.held_administrative_payload_bytes()?;
        self.publish_root_with_required_dependencies(next, &[(page_key(&digest), &bytes)], Some(credit))
    }

    /// Read using only the mapping selected by this Pool runtime.
    pub fn read_allocation_trial(&self, block: u64, retained: bool) -> Result<Option<Vec<u8>>> {
        let Some(digest) = self.root.allocation_page else { return Ok(None); };
        let (page, _) = Page::load(&self.pool, digest)?;
        let map = if retained { page.retained } else { page.live };
        map.get(&block).map(|body| read_body(*body, &self.pool)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::unix::fs::FileExt;

    fn write(owner: &mut PoolRuntime, block: u64, bytes: &[u8]) {
        owner.edit_allocation_trial(AllocationTrialEdit::Write { block, bytes }).unwrap();
    }

    fn selected(owner: &PoolRuntime) -> Page {
        Page::load(&owner.pool, owner.root.allocation_page.unwrap()).unwrap().0
    }

    fn cold(config: &PoolConfig, read_only: bool) -> Result<PoolRuntime> {
        let open = if read_only { Pool::open_read_only_existing } else { Pool::open };
        PoolRuntime::open(open(config.clone(), PoolProperties::default(), &StoreOptions::default())?)
    }

    fn span_selectors(path: &Path) -> [[u8; 88]; 2] {
        let image = std::fs::File::open(path.join("device.img")).unwrap();
        [274432, 278528].map(|offset| {
            let mut slot = [0; 88];
            image.read_exact_at(&mut slot, offset).unwrap();
            slot
        })
    }

    #[test]
    fn root_bound_allocation_reuses_committed_space_after_selected_release() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "guard", 17);
        write(&mut owner, 10, b"retained original");
        let old = selected(&owner).live[&10];
        let span = span_selectors(dir.path());
        let config = owner.pool.config().clone();
        owner.edit_allocation_trial(AllocationTrialEdit::Retain).unwrap();
        owner.edit_allocation_trial(AllocationTrialEdit::Trim { block: 10 }).unwrap();
        write(&mut owner, 20, b"later body");
        let before = selected(&owner);
        assert_eq!(before.retained[&10], old);
        assert_ne!(before.live[&20].slot, old.slot);
        drop(owner);
        let mut owner = cold(&config, false).unwrap();
        assert_eq!(owner.read_allocation_trial(10, true).unwrap().as_deref(), Some(b"retained original".as_slice()));
        assert_eq!(owner.read_allocation_trial(10, false).unwrap(), None);
        owner.edit_allocation_trial(AllocationTrialEdit::Release).unwrap();
        for block in 30..34 {
            write(&mut owner, block, b"exact replacement");
            let new = selected(&owner).live[&block];
            assert_eq!(new.slot, old.slot);
            assert!(new.birth > old.birth);
            assert!(read_body(old, &owner.pool).is_err());
            if block != 33 {
                owner.edit_allocation_trial(AllocationTrialEdit::Trim { block }).unwrap();
            }
        }
        drop(owner);
        let owner = cold(&config, true).unwrap();
        assert_eq!(owner.read_allocation_trial(33, false).unwrap().as_deref(), Some(b"exact replacement".as_slice()));
        assert_eq!(owner.read_allocation_trial(20, false).unwrap().as_deref(), Some(b"later body".as_slice()));
        assert_eq!(owner.read_allocation_trial(10, true).unwrap(), None);
        assert!(owner.open_volume("guard").is_ok());
        assert_eq!(span_selectors(dir.path()), span);
    }

    #[test]
    fn root_bound_allocation_release_child() {
        let Some(dir) = std::env::var_os("TIDEFS_ALLOCATION_CUT_CHILD") else { return; };
        let dir = PathBuf::from(dir);
        let mut owner = crate::tests::runtime(&dir);
        std::fs::write(dir.join("arm"), b"release retained view").unwrap();
        owner.edit_allocation_trial(AllocationTrialEdit::Release).unwrap();
        panic!("expected a process cut at the canonical selector");
    }

    #[test]
    #[ignore = "requires the Linux validation/selector-activation/fault.c interposer"]
    fn root_bound_allocation_cuts_release_at_actual_selector() {
        let shim = PathBuf::from(std::env::var_os("TIDEFS_ALLOCATION_CUT_SHIM").unwrap());
        assert!(shim.is_file() && shim.is_absolute());
        for (mode, code, lost) in [("cut-first", 192, false), ("cut-second", 193, true)] {
            let dir = tempfile::tempdir().unwrap();
            let mut owner = crate::tests::runtime(dir.path());
            crate::tests::create_volume(&mut owner, "guard", 17);
            write(&mut owner, 1, b"retained predecessor body");
            let predecessor = selected(&owner).live[&1];
            owner.edit_allocation_trial(AllocationTrialEdit::Retain).unwrap();
            owner.edit_allocation_trial(AllocationTrialEdit::Trim { block: 1 }).unwrap();
            write(&mut owner, 2, b"surviving logical block");
            let span = span_selectors(dir.path());
            let config = owner.pool.config().clone();
            let generation = owner.generation();
            drop(owner);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "root_allocation::tests::root_bound_allocation_release_child", "--nocapture"])
                .env("LD_PRELOAD", &shim)
                .env("TIDEFS_ALLOCATION_CUT_CHILD", dir.path())
                .env("TIDEFS_SELECTOR_QA_MEMBER", dir.path().join("device.img"))
                .env("TIDEFS_SELECTOR_QA_ARM", dir.path().join("arm"))
                .env("TIDEFS_SELECTOR_QA_MODE", mode)
                .output().unwrap();
            assert_eq!(output.status.code(), Some(code), "{mode}: {:?}", output);
            let offline = cold(&config, true).unwrap();
            assert_eq!(offline.generation(), generation + u64::from(lost));
            assert_eq!(offline.read_allocation_trial(1, false).unwrap(), None);
            assert_eq!(offline.read_allocation_trial(1, true).unwrap().as_deref(),
                (!lost).then_some(b"retained predecessor body".as_slice()));
            assert_eq!(offline.read_allocation_trial(2, false).unwrap().as_deref(),
                Some(b"surviving logical block".as_slice()));
            assert_eq!(span_selectors(dir.path()), span);
            drop(offline);
            let mut writable = cold(&config, false).unwrap();
            write(&mut writable, 3, b"issued after cold recovery");
            let new = selected(&writable).live[&3];
            assert_eq!(new.slot == predecessor.slot, lost);
            assert!(new.birth > predecessor.birth);
            assert_eq!(span_selectors(dir.path()), span);
            eprintln!("{mode}: exact generation {}, old slot {} -> {}", generation + u64::from(lost), predecessor.slot, new.slot);
        }
    }

    #[test]
    fn root_bound_allocation_refuses_damaged_selection_and_ignores_unselected_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "guard", 18);
        write(&mut owner, 1, b"selected body");
        let page = selected(&owner);
        let body = page.live[&1];
        let occupied = page.occupied().unwrap();
        let spare = (0..page.slots).find(|slot| !occupied.contains_key(slot)).unwrap();
        let key = ObjectKey::from_content(b"staged outside selection");
        owner.pool.trial_write_body(spare, key, b"staged outside selection").unwrap();
        let config = owner.pool.config().clone();
        drop(owner);
        let owner = cold(&config, true).unwrap();
        assert_eq!(selected(&owner).occupied().unwrap().len(), 1);
        assert_eq!(owner.pool.get(DeviceIoClass::Data, key).unwrap(), None);
        assert_eq!(owner.read_allocation_trial(1, false).unwrap().as_deref(), Some(b"selected body".as_slice()));
        drop(owner);
        let image = OpenOptions::new().read(true).write(true).open(dir.path().join("device.img")).unwrap();
        image.write_all_at(b"!", page.range.start + u64::from(body.slot) * tidefs_local_object_store::pool::DETACHED_SLOT_BYTES + 96).unwrap();
        image.sync_data().unwrap();
        assert!(cold(&config, true).is_err());
        assert!(cold(&config, false).is_err());
    }
}
