// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Admission of the direct-root singleton format. The ordinary Store feature
//! mask intentionally does not allow this format, including on read-only opens.

use super::{
    acquire_import_lock, hex_uuid, read_member_label_from_file, release_import_lock,
    DeviceHandle, ImportClaim, ImportError, ImportedPool, OwnedLabels, PoolImportOwner,
    PoolImportStats,
};
use std::{fs::File, io::{Seek, SeekFrom}, os::unix::fs::FileExt, path::Path};
use tidefs_canonical_frame::overwrite_arena::{Geometry, Identity};
use tidefs_pool_scan::{scan_open_labels_with_offsets, PoolAssembler, PoolConfig};
use tidefs_types_pool_label_core::{
    features::{OVERWRITE_ARENA_INCOMPAT, POOL_LABEL_V1}, DeviceClass, PoolRedundancyPolicy,
    PoolState, POOL_LABEL_SIZE,
};

type Result<T> = std::result::Result<T, ImportError>;

fn refusal(msg: impl Into<String>) -> ImportError {
    ImportError::Assembly { msg: msg.into() }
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
}

impl AdmittedMember {
    pub fn member(&self) -> &File {
        let OwnedLabels::Unchanged { devices } = &self.owner.labels else {
            unreachable!("arena admission always retains an unmodified singleton label")
        };
        &devices[0].file
    }

    pub fn identity(&self) -> Identity { self.identity }
    pub fn geometry(&self) -> Geometry { self.geometry }
    pub fn is_read_only(&self) -> bool { self.read_only }

    pub fn retain_member_io(&self) -> Result<File> { self.owner.retain_member_io() }

    pub fn export(self) -> Result<()> { self.owner.export() }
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
    Ok(AdmittedMember { owner, identity: expected, geometry, read_only })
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
        || label.features_ro_compat != 0 || label.features_compat != 0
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
