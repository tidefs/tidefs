// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Admission of the direct-root singleton format. The ordinary Store feature
//! mask intentionally does not allow this format, including on read-only opens.

use super::{
    acquire_import_lock, hex_uuid, lock_import_directory, lock_import_record,
    read_member_label_from_file, release_import_lock,
    DeviceHandle, ImportClaim, ImportError, ImportedPool, OwnedLabels, PoolImportOwner,
    PoolImportStats,
};
use std::{collections::{BTreeMap, BTreeSet}, fs::File, io::{Seek, SeekFrom}, os::unix::fs::FileExt, path::Path};
use tidefs_canonical_frame::{
    overwrite_arena::{root::Root, view::InodeKey, ArenaRef, Geometry, Identity, Selection}, FRAME_BYTES,
};
use tidefs_local_member::overwrite_selector::{self, Selector};
use tidefs_pool_scan::{scan_open_labels_with_offsets, PoolAssembler, PoolConfig};
use tidefs_types_pool_label_core::{
    features::{DEVICE_HEALTH_STATE, OVERWRITE_ARENA_INCOMPAT, POOL_LABEL_V1, POOL_REDUNDANCY_POLICY}, DeviceClass, PoolRedundancyPolicy,
    PoolState, POOL_LABEL_SIZE,
};

#[cfg(target_os = "linux")]
pub mod host;
pub mod seed;
pub mod writer;

type Result<T> = std::result::Result<T, ImportError>;

fn refusal(msg: impl Into<String>) -> ImportError {
    ImportError::Assembly { msg: msg.into() }
}

pub const ROOT_INODE: InodeKey = InodeKey(1, 1);

pub type Birth = (u64, u64);
pub type MappingKey = (InodeKey, u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Allocation {
    pub birth: Birth,
    pub introduced: u64,
    pub death: u64,
}

impl Allocation {
    pub(crate) fn covers(self, generation: u64) -> bool {
        self.introduced <= generation && (self.death == 0 || generation < self.death)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Locator {
    pub grain: u64,
    pub birth: Birth,
    pub digest: [u8; 32],
}

#[derive(Clone)]
pub struct Inode {
    pub name: Vec<u8>,
    pub mode: u32,
    pub size: u64,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub data_version: u64,
    pub metadata_version: u64,
    pub times_ns: [i64; 4],
    pub subtree_revision: u64,
}

pub struct ViewState {
    pub root_inode: Option<Inode>,
    pub inodes: BTreeMap<InodeKey, Inode>,
    pub mappings: BTreeMap<MappingKey, Locator>,
}

pub struct RetainedState {
    pub id: u64,
    pub generation: u64,
    pub files: ViewState,
}

/// The verified maps and exact arena pages, retained from the cold walk.
/// Free grains are the complement of `ranges` within the member geometry.
pub struct RecoveredState {
    pub root: Root,
    pub pages: BTreeMap<u64, ArenaRef>,
    pub(super) retained_slots: BTreeSet<u64>,
    pub ranges: BTreeMap<u64, Allocation>,
    pub retired: BTreeSet<u64>,
    pub live: ViewState,
    pub retained: Option<RetainedState>,
}

/// The runtime takes ownership of this claim. Retain the same import record
/// with every delegated member operation until I/O terminates. The descriptor
/// is read-only when admitted for inspection; the root selector, not this
/// claim, grants a writable epoch after verified recovery.
pub struct AdmittedMember {
    owner: PoolImportOwner,
    identity: Identity,
    geometry: Geometry,
    read_only: bool,
    handoff_attempted: bool,
    publisher: Option<overwrite_selector::Publisher>,
}

impl AdmittedMember {
    pub fn member(&self) -> &File {
        let OwnedLabels::Unchanged { devices } = &self.owner.labels else {
            unreachable!("arena admission always retains an unmodified singleton label")
        };
        &devices[0].file
    }

    pub fn identity(&self) -> Identity { self.identity }
    pub fn pool_name(&self) -> &str { &self.owner.imported().config.pool_name }
    pub fn geometry(&self) -> Geometry { self.geometry }
    pub fn is_read_only(&self) -> bool { self.read_only }

    pub fn retain_member_io(&self) -> Result<File> { self.owner.retain_member_io() }

    fn read_root(&self, choice: tidefs_canonical_frame::overwrite_arena::Choice) -> std::result::Result<Root, overwrite_selector::Error> {
        let offset = Geometry::page_offset(choice.root.slot)
            .ok_or(overwrite_selector::Error::UnverifiedClosure)?;
        let mut frame = [0; FRAME_BYTES];
        self.member().read_exact_at(&mut frame, offset)?;
        Root::verify(self.identity, self.geometry, choice, &frame)
            .map_err(|_| overwrite_selector::Error::UnverifiedClosure)
    }

    /// Verify the selected descriptor from its physical slot. Does not
    /// read descendant trees or authorize serving a filesystem.
    pub fn inspect_selected_root(&self, key: &[u8; 32]) -> Result<(Selection, Root)> {
        let mut root = None;
        let selection = Selector::new(self.member(), key, self.identity).recover(|choice| {
            root = Some(self.read_root(choice)?);
            Ok(())
        }).map_err(|error| refusal(format!("verify selected overwrite arena root: {error:?}")))?;
        Ok((selection, root.expect("selector verified the winning root")))
    }

    /// Rebuild the protected slots from the selected metadata. Nothing is
    /// repaired or made writable by this observation.
    pub fn inspect_metadata(&self, key: &[u8; 32]) -> Result<VerifiedMetadata> {
        let (selection, root) = self.inspect_selected_root(key)?;
        let census = super::overwrite_arena_graph::verify(self.member(), self.geometry, selection.winner.choice(), root)
            .map_err(|error| refusal(format!("verify selected overwrite arena metadata: {error}")))?;
        Ok(VerifiedMetadata { selection, state: census })
    }

    /// Verify the graph and converge the selector copies before spending
    /// the reserved takeover page. Reissue no grants in a recovered epoch.
    pub fn begin_writable_epoch(&mut self, key: &[u8; 32]) -> Result<WritableEpoch> {
        use tidefs_canonical_frame::overwrite_arena::{ArenaRef, Choice, ARENA_SLOTS};
        if self.read_only { return Err(refusal("read-only arena cannot begin a writable epoch")); }
        if self.handoff_attempted {
            return Err(refusal("arena handoff was already attempted; reopen under a new import claim"));
        }
        // Drain even this claim's delegated I/O before repairing choices or
        // selecting an epoch. Keep the import-record lock through handoff.
        let pool = self.identity.pool;
        let path = self.owner.lock_dir.join(hex_uuid(&pool));
        let takeover = {
            let _admission = lock_import_directory(&self.owner.lock_dir)?;
            let record = self.owner.open_current_record(&path)?;
            lock_import_record(&record, &path, pool, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
            record
        };
        // A failed attempt can have prepared a witness or started writing
        // normal copies. Do not recover around uncertainty in this owner.
        self.handoff_attempted = true;
        let mut observed = None;
        let mut failure = None;
        let mut publisher = Selector::new(self.member(), key, self.identity).repair(|choice| {
            let root = self.read_root(choice)?;
            let census = super::overwrite_arena_graph::verify(self.member(), self.geometry, choice, root).map_err(|error| {
                failure = Some(error.to_string());
                overwrite_selector::Error::UnverifiedClosure
            })?;
            observed = Some((root, census));
            Ok(())
        }).map_err(|error| refusal(format!("arena takeover: {}", failure.unwrap_or_else(|| format!("{error:?}")))))?;
        let (root, mut census) = observed.expect("repair verified the winning graph");
        let old = publisher.head().map_err(|error| refusal(format!("arena takeover: {error:?}")))?;
        let slot = (0..ARENA_SLOTS).find(|slot| !census.pages.contains_key(slot))
            .ok_or_else(|| refusal("no arena page remains for writer handoff"))?;
        let epoch = old.choice().root.epoch.checked_add(1).ok_or_else(|| refusal("arena epoch exhausted"))?;
        let generation = old.choice().generation.checked_add(1).ok_or_else(|| refusal("arena generation exhausted"))?;
        let mut choice = Choice { generation, root: ArenaRef { slot, epoch, sequence: 0, digest: [0; 32] }, predecessor: old.tag() };
        let mut frame = [0; FRAME_BYTES];
        choice.root = root.encode(self.identity, self.geometry, choice, &mut frame)
            .map_err(|error| refusal(format!("encode arena handoff: {error:?}")))?;
        self.member().write_all_at(&frame, Geometry::page_offset(slot).expect("bounded arena slot"))
            .map_err(|error| refusal(format!("stage arena handoff: {error}")))?;
        publisher.publish(choice, |candidate| {
            if self.read_root(candidate)? != root { return Err(overwrite_selector::Error::UnverifiedClosure); }
            // Reverify descendants after the prepare barrier, before either
            // normal copy can select the handoff. No new graph is introduced.
            census = super::overwrite_arena_graph::verify(self.member(), self.geometry, candidate, root)
                .map_err(|_| overwrite_selector::Error::UnverifiedClosure)?;
            Ok(())
        }).map_err(|error| refusal(format!("select arena handoff: {error:?}")))?;
        drop(takeover);
        // Both normal copies and the witness now exclude the former root.
        self.publisher = Some(publisher);
        Ok(WritableEpoch { choice, state: census })
    }

    pub fn export(self) -> Result<()> { self.owner.export() }
}

/// Initial state for the writer. Publication authority stays with the
/// admitted member; dropping this observation does not detach it.
pub struct WritableEpoch {
    pub choice: tidefs_canonical_frame::overwrite_arena::Choice,
    pub state: RecoveredState,
}

/// Observation of the exact selected metadata, not permission to allocate.
pub struct VerifiedMetadata {
    pub selection: Selection,
    pub state: RecoveredState,
}

/// Take the existing Pool import exclusion, then read the exact opened
/// member again. No legacy Store open, replay, label activation or data scan
/// takes place. The caller must still verify the selected arena closure.
/// The first format has one fixed member and no mutable label lifecycle.
pub fn admit(path: &Path, lock_dir: &Path, expected: Identity, read_only: bool) -> Result<AdmittedMember> {
    let mut device = if read_only { DeviceHandle::open_ro(path, 0)? }
        else { DeviceHandle::open_rw(path, 0)? };
    let before = identify(&mut device, expected)?;
    let record = acquire_import_lock(&lock_dir.join(hex_uuid(&expected.pool)), expected.pool, ImportClaim::Ordinary)?;
    let confirmed = identify(&mut device, expected).and_then(|after| {
        if after.1 != before.1 || after.2 != before.2 {
            return Err(refusal("overwrite arena changed during import admission"));
        }
        Ok(after)
    });
    let (config, geometry, _) = match confirmed {
        Ok(confirmed) => confirmed,
        Err(error) => {
            if let Err(release) = release_import_lock(lock_dir, &expected.pool) {
                return Err(refusal(format!("{error}; release refused arena claim: {release}")));
            }
            return Err(error);
        }
    };
    let stats = PoolImportStats {
        read_only,
        superblock_verified: true,
        devices_opened: 1,
        ..PoolImportStats::default()
    };
    let owner = PoolImportOwner {
        imported: ImportedPool { config, stats },
        device_paths: vec![path.to_path_buf()],
        lock_dir: lock_dir.to_path_buf(),
        labels: OwnedLabels::Unchanged { devices: vec![device] },
        import_record: record,
        persistent_carrier: false,
    };
    Ok(AdmittedMember { owner, identity: expected, geometry, read_only, handoff_attempted: false, publisher: None })
}

fn identify(
    device: &mut DeviceHandle, expected: Identity,
) -> Result<(PoolConfig, Geometry, tidefs_types_pool_label_core::PoolLabelV1)> {
    use std::os::unix::fs::FileTypeExt;
    let path = device.device_path.as_path();
    let backing = device.file.metadata().map_err(|error| refusal(error.to_string()))?.file_type();
    if !(backing.is_file() || backing.is_block_device()) {
        return Err(refusal("overwrite arena member is not byte-addressable"));
    }
    let scanned = scan_open_labels_with_offsets([(path, &mut device.file)])
        .map_err(|error| refusal(error.to_string()))?;
    let config = PoolAssembler::assemble(&scanned.entries, None).map_err(|error| refusal(error.to_string()))?;
    let offset = *scanned.offsets.get(path).ok_or_else(|| refusal("overwrite arena label missing"))?;
    let (label, layout, roster, lifecycle) = read_member_label_from_file(&mut device.file, path, offset)?;
    if label.pool_guid != expected.pool || label.device_guid != expected.member || config.pool_uuid != expected.pool
        || label.device_count != 1 || label.device_index != 0 || !config.is_complete()
        || label.features_incompat != (POOL_LABEL_V1 | OVERWRITE_ARENA_INCOMPAT)
        || label.features_ro_compat != 0
        || label.features_compat != (DEVICE_HEALTH_STATE | POOL_REDUNDANCY_POLICY)
        || label.pool_state != PoolState::Exported || config.state != PoolState::Exported
        || label.commit_group != 0 || label.label_commit_group != 0 || label.topology_generation != 0
        || label.system_area_pointer != 0 || label.system_area_size != 0
        || label.redundancy_policy != (PoolRedundancyPolicy::Replicated { copies: 1 })
        || !matches!(label.device_class, DeviceClass::Hdd | DeviceClass::Ssd | DeviceClass::Nvme)
        || label.device_health != 0 || layout.is_some() || roster.is_some() || lifecycle.is_some()
    {
        return Err(refusal("overwrite arena requires its exact exported singleton format"));
    }
    let bytes = device.file.seek(SeekFrom::End(0)).map_err(|error| refusal(error.to_string()))?;
    if label.device_capacity_bytes != bytes {
        return Err(refusal("overwrite arena capacity differs from its label"));
    }
    let geometry = Geometry::from_member_bytes(bytes, POOL_LABEL_SIZE as u64)
        .ok_or_else(|| refusal("member cannot hold the overwrite arena geometry"))?;
    // This first layout never updates its labels. Mixed copies could admit
    // two different interpreters for the same ranges, so do not select one.
    let mut primary = vec![0; POOL_LABEL_SIZE];
    let mut backup = vec![0; POOL_LABEL_SIZE];
    device.file.read_exact_at(&mut primary, 0).map_err(|error| refusal(error.to_string()))?;
    device.file.read_exact_at(&mut backup, bytes - POOL_LABEL_SIZE as u64)
        .map_err(|error| refusal(error.to_string()))?;
    if primary != backup || tidefs_types_pool_label_core::decode_label(&primary).ok().as_ref() != Some(&label) {
        return Err(refusal("overwrite arena immutable label copies disagree"));
    }
    device.label_offset = offset;
    Ok((config, geometry, label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_canonical_frame::overwrite_arena::{DATA_START, GRAIN_BYTES};
    use tidefs_types_pool_label_core::{encode_label, PoolLabelV1};

    const ID: Identity = Identity { pool: [0x55; 16], member: [0x66; 16] };
    const CAPACITY: u64 = DATA_START + 4 * GRAIN_BYTES + POOL_LABEL_SIZE as u64;

    fn fixture(directory: &Path) -> (std::path::PathBuf, File) {
        fixture_as(directory, ID)
    }

    fn fixture_as(directory: &Path, identity: Identity) -> (std::path::PathBuf, File) {
        let path = directory.join("member");
        let file = std::fs::OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
        file.set_len(CAPACITY).unwrap();
        let mut label = PoolLabelV1::new(identity.pool, identity.member, "arena-test");
        label.pool_state = PoolState::Exported;
        label.features_incompat = POOL_LABEL_V1 | OVERWRITE_ARENA_INCOMPAT;
        label.device_capacity_bytes = CAPACITY;
        let mut buf = vec![0; POOL_LABEL_SIZE];
        encode_label(&label, &mut buf).unwrap();
        file.write_all_at(&buf, 0).unwrap();
        file.write_all_at(&buf, CAPACITY - POOL_LABEL_SIZE as u64).unwrap();
        file.sync_data().unwrap();
        (path, file)
    }

    #[test]
    fn same_import_claim_and_member_survive_path_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = fixture(dir.path());
        let locks = dir.path().join("locks");
        let member = admit(&path, &locks, ID, false).unwrap();
        assert_eq!(member.identity(), ID);
        assert_eq!(member.geometry().grains(), 4);
        assert!(!member.is_read_only());
        assert!(matches!(admit(&path, &locks, ID, false), Err(ImportError::AlreadyImported { .. })));
        let retained = dir.path().join("retained");
        std::fs::rename(&path, &retained).unwrap();
        fixture(dir.path());
        file.write_all_at(&[0x5a], DATA_START).unwrap();
        let mut byte = [0];
        member.member().read_exact_at(&mut byte, DATA_START).unwrap();
        assert_eq!(byte, [0x5a]);
        member.export().unwrap();
        let reopened = admit(&retained, &locks, ID, true).unwrap();
        assert!(reopened.is_read_only());
        assert!(reopened.member().write_at(&[0x11], DATA_START).is_err());
        reopened.export().unwrap();
    }

    #[test]
    fn legacy_import_and_export_refuse_before_touching_media() {
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = fixture(dir.path());
        let paths = [path];
        let locks = dir.path().join("locks");
        for read_only in [true, false] {
            assert!(matches!(
                super::super::pool_import_owned_for_filesystem_mount(&paths, &locks, read_only),
                Err(ImportError::IncompatibleFeatures { unsupported: OVERWRITE_ARENA_INCOMPAT }),
            ));
        }
        assert!(matches!(super::super::pool_export(&paths, &locks, true),
            Err(ImportError::IncompatibleFeatures { unsupported: OVERWRITE_ARENA_INCOMPAT })));
        let mut expected = vec![0; POOL_LABEL_SIZE];
        let mut observed = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut expected, CAPACITY - POOL_LABEL_SIZE as u64).unwrap();
        file.read_exact_at(&mut observed, 0).unwrap();
        assert_eq!(observed, expected);
        let decoded = tidefs_types_pool_label_core::decode_label(&observed).unwrap();
        assert_eq!(decoded.features_incompat, POOL_LABEL_V1 | OVERWRITE_ARENA_INCOMPAT);
        assert_eq!(decoded.pool_state, PoolState::Exported);
    }

    #[test]
    fn wrong_identity_capacity_or_redundant_label_refuses_before_claim() {
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = fixture(dir.path());
        let locks = dir.path().join("locks");
        assert!(admit(&path, &locks, Identity { member: [0x77; 16], ..ID }, false).is_err());
        file.set_len(CAPACITY + 4096).unwrap();
        assert!(admit(&path, &locks, ID, false).is_err());
        file.set_len(CAPACITY).unwrap();
        file.write_all_at(&[0xff], CAPACITY - POOL_LABEL_SIZE as u64).unwrap();
        assert!(admit(&path, &locks, ID, false).is_err());
        assert!(!locks.exists());
    }

    #[test]
    fn exact_selected_descriptor_is_read_without_store_and_damage_does_not_fall_back() {
        use tidefs_canonical_frame::{
            overwrite_arena::{root::TreeRoot, ArenaRef, Choice, SELECTOR_OFFSETS}, DatasetId,
        };
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = fixture(dir.path());
        let locks = dir.path().join("locks");
        let geometry = Geometry::from_member_bytes(CAPACITY, POOL_LABEL_SIZE as u64).unwrap();
        let reference = |slot| ArenaRef { slot, epoch: 1, sequence: slot + 1, digest: [0; 32] };
        let tree = |slot| TreeRoot { reference: reference(slot), level: 0 };
        let root = Root {
            dataset: DatasetId([0x77; 16]), namespace: reference(1), inode: tree(2), logical: tree(3),
            physical: tree(4), retirement: tree(5), retained: tree(6),
        };
        let key = [0x44; 32];
        let mut frame = [0; FRAME_BYTES];
        let mut first = Choice { generation: 1, root: reference(7), predecessor: [0; 32] };
        first.root = root.encode(ID, geometry, first, &mut frame).unwrap();
        file.write_all_at(&frame, Geometry::page_offset(first.root.slot).unwrap()).unwrap();
        let encoded = first.encode(&key, ID, &mut frame).unwrap();
        for offset in SELECTOR_OFFSETS { file.write_all_at(&frame, offset).unwrap(); }
        file.sync_data().unwrap();

        let member = admit(&path, &locks, ID, true).unwrap();
        let (selected, observed) = member.inspect_selected_root(&key).unwrap();
        assert_eq!(observed, root);
        assert_eq!(selected.winner.choice(), first);
        assert!(member.inspect_selected_root(&[0x54; 32]).is_err());
        member.export().unwrap();

        let mut second = Choice {
            generation: 2,
            root: ArenaRef { slot: 8, epoch: 2, sequence: 0, digest: [0; 32] },
            predecessor: encoded.tag(),
        };
        second.root = root.encode(ID, geometry, second, &mut frame).unwrap();
        let second_offset = Geometry::page_offset(second.root.slot).unwrap();
        file.write_all_at(&frame, second_offset).unwrap();
        second.encode(&key, ID, &mut frame).unwrap();
        file.write_all_at(&frame, SELECTOR_OFFSETS[2]).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&frame, SELECTOR_OFFSETS[0]).unwrap();
        file.sync_data().unwrap();
        // Both normal choices survive; selection must take the successor.
        let member = admit(&path, &locks, ID, true).unwrap();
        assert_eq!(member.inspect_selected_root(&key).unwrap().0.winner.choice(), second);
        file.write_all_at(&[0], second_offset).unwrap();
        file.sync_data().unwrap();
        assert!(member.inspect_selected_root(&key).is_err());
        let mut unchanged = [0; FRAME_BYTES];
        member.member().read_exact_at(&mut unchanged, SELECTOR_OFFSETS[0]).unwrap();
        assert_eq!(unchanged, frame);
        member.export().unwrap();
    }

    mod graph;

    #[test]
    fn delegated_io_prevents_release_of_the_exact_claim() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = fixture(dir.path());
        let locks = dir.path().join("locks");
        let member = admit(&path, &locks, ID, false).unwrap();
        let custody = member.retain_member_io().unwrap();
        assert!(matches!(member.export(), Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == ID.pool));
        let current = File::open(locks.join(hex_uuid(&ID.pool))).unwrap();
        assert_eq!(rustix::fs::flock(&current, rustix::fs::FlockOperation::NonBlockingLockExclusive), Err(rustix::io::Errno::WOULDBLOCK));
        drop(custody);
        rustix::fs::flock(&current, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    }
}
