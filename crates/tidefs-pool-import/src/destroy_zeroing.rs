// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    DestroyLabelCopy, DeviceHandle, ImportError, PreparedDestroyDevice, RedundantLabelCopyOffsets,
    verify_admin_label_features, verify_admin_label_layout,
};
use std::path::PathBuf;
use tidefs_local_object_store::LocalObjectStore;
use tidefs_types_pool_label_core::{POOL_LABEL_SIZE, PoolLabelV1, PoolState, decode_label};

type Id = [u8; 16];
type Witness = [u8; 32];
type Evidence = (Id, Id, Witness);

fn invalid(msg: &str) -> ImportError {
    ImportError::Assembly { msg: msg.into() }
}

pub(super) fn evidence(
    handle: &mut DeviceHandle,
    offsets: RedundantLabelCopyOffsets,
) -> Result<Option<Evidence>, ImportError> {
    let Some(backup) = offsets.backup else {
        return Ok(None);
    };
    LocalObjectStore::read_open_destroy_evidence(&mut handle.file, &handle.device_path, backup)
        .map_err(|error| invalid(&format!("{}: {error}", handle.device_path.display())))
}

pub(super) fn require_identity(
    found: Option<Evidence>,
    label: &PoolLabelV1,
) -> Result<(Id, u64, Witness), ImportError> {
    match found {
        Some((pool, member, witness)) if pool == label.pool_guid && member == label.device_guid => {
            Ok((member, label.device_capacity_bytes, witness))
        }
        _ => Err(invalid(
            "label zeroing requires each exact member's retained Store identity",
        )),
    }
}

pub(super) fn roster_witness(
    pool: Id,
    name: &str,
    members: &mut [(Id, u64)],
) -> Result<Witness, ImportError> {
    members.sort_unstable();
    if members.is_empty() || members.windows(2).any(|p| p[0].0 == p[1].0) {
        return Err(invalid(
            "label zeroing requires exactly every current Pool member once",
        ));
    }
    let mut digest = blake3::Hasher::new_derive_key("tidefs:offline-destroy:zeroing-roster");
    digest.update(&pool);
    digest.update(&(name.len() as u64).to_le_bytes());
    digest.update(name.as_bytes());
    digest.update(&(members.len() as u64).to_le_bytes());
    for (id, capacity) in members {
        digest.update(id);
        digest.update(&capacity.to_le_bytes());
    }
    Ok(*digest.finalize().as_bytes())
}

pub(super) fn publish_and_zero(
    devices: &mut [PreparedDestroyDevice],
    pool: Id,
    witness: &Witness,
) -> Result<(), ImportError> {
    for device in devices.iter_mut() {
        if !evidence(&mut device.handle, device.copy_offsets)?
            .is_some_and(|(_, _, w)| &w == witness)
        {
            LocalObjectStore::write_open_destroy_witness(
                &device.handle.file,
                &device.handle.device_path,
                witness,
            )
            .map_err(|error| invalid(&error.to_string()))?;
        }
    }
    for device in devices.iter_mut() {
        device.handle.sync_label_writes()?;
    }
    for device in devices.iter_mut() {
        if !evidence(&mut device.handle, device.copy_offsets)?
            .is_some_and(|(p, _, w)| p == pool && &w == witness)
        {
            return Err(invalid(
                "could not verify the durable Pool label-zeroing roster",
            ));
        }
    }
    zero(devices.iter_mut().map(|d| (&mut d.handle, d.copy_offsets)))
}

/// The ordinary label path remains the only way to authorize a new intent.
/// Here the complete, previously synced witness supplants labels that may
/// have already been zeroed. No path is reopened after admission.
pub(super) fn resume(paths: &[PathBuf], pool: Id, name: &str) -> Result<bool, ImportError> {
    let mut handles = paths
        .iter()
        .map(|p| DeviceHandle::open_rw(p, 0))
        .collect::<Result<Vec<_>, _>>()?;
    #[cfg(target_os = "linux")]
    super::verify_disjoint_member_ranges(&mut handles)?;
    let mut members = Vec::new();
    let mut offsets = Vec::new();
    let mut persisted = Vec::new();
    for handle in &mut handles {
        let copy = handle.redundant_label_copy_offsets()?;
        let Some((id, member, witness)) = evidence(handle, copy)? else {
            return Ok(false);
        };
        if id != pool || witness == [0; 32] {
            return Ok(false);
        }
        let capacity = copy
            .backup
            .expect("Store header exists only with separated labels")
            + POOL_LABEL_SIZE as u64;
        members.push((member, capacity));
        offsets.push((copy, member, capacity));
        persisted.push(witness);
    }
    let expected = roster_witness(pool, name, &mut members)?;
    if persisted.iter().any(|w| w != &expected) {
        return Ok(false);
    }
    for (handle, (copy, member, capacity)) in handles.iter_mut().zip(offsets.iter().copied()) {
        for offset in [Some(copy.primary), copy.backup].into_iter().flatten() {
            let raw = handle.read_bytes_at(offset, POOL_LABEL_SIZE as u64)?;
            // Valid labels must agree with the completed intent. An invalid
            // copy may be a partial zero write and cannot grant ownership.
            if let Ok(label) = decode_label(&raw) {
                if label.pool_guid != pool
                    || label.device_guid != member
                    || label.device_capacity_bytes != capacity
                    || label.pool_name_str() != name
                    || label.pool_state != PoolState::Destroyed
                    || label.is_clustered()
                {
                    return Err(invalid(
                        "zeroing witness conflicts with a valid discovery label",
                    ));
                }
                verify_admin_label_features(&label, &handle.device_path, offset)?;
                verify_admin_label_layout(&raw, capacity, &handle.device_path, offset)?;
            }
        }
    }
    super::confirm_destroy_label_publication(pool, || {
        // A previous process may have written every witness but died before
        // its first barrier. Re-establish durability before erasure on retry.
        for handle in &mut handles {
            handle.sync_label_writes()?;
        }
        for (handle, (copy, member, _)) in handles.iter_mut().zip(offsets.iter().copied()) {
            if evidence(handle, copy)? != Some((pool, member, expected)) {
                return Err(invalid(
                    "could not reverify the durable Pool label-zeroing roster",
                ));
            }
        }
        zero(handles.iter_mut().zip(offsets.into_iter().map(|(copy, _, _)| copy)))?;
        Ok(true)
    })
}

fn zero<'a>(
    members: impl Iterator<Item = (&'a mut DeviceHandle, RedundantLabelCopyOffsets)>,
) -> Result<(), ImportError> {
    let mut members: Vec<_> = members.collect();
    let blank = vec![0; POOL_LABEL_SIZE];
    for family in [DestroyLabelCopy::Backup, DestroyLabelCopy::Primary] {
        for (handle, offsets) in &mut members {
            if let Some(offset) = offsets.get(family) {
                if handle.read_bytes_at(offset, POOL_LABEL_SIZE as u64)? != blank {
                    handle.write_label_bytes_at(offset, &blank)?;
                }
            }
        }
        for (handle, _) in &mut members {
            handle.sync_label_writes()?;
        }
        for (handle, offsets) in &mut members {
            if let Some(offset) = offsets.get(family) {
                handle.verify_label_bytes_at(offset, &blank)?;
            }
        }
    }
    Ok(())
}
