// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Join one verified Pool root to the ordinary block geometry and publisher.
use super::{dirty, ordinary_volume::Verified, Member};
use crate::ordinary::{
    catalog::{self, TargetKind},
    publish::WriteBase,
    receipt::{admit_pool_root, admit_volume_writer},
    rollover,
};
use kernel::prelude::*;

#[inline(never)]
pub(super) fn check(
    member: &Member,
    pool: &str,
    name: &str,
    write: bool,
) -> Result<(Verified, Option<WriteBase>)> {
    let mut admitted = if write { admit_volume_writer(member, pool)? }
        else { admit_pool_root(member, pool, false)? };
    let (index_in_catalog, reference) = catalog::resolve(
        admitted.bytes.as_slice(),
        name,
        admitted.id.device_guid,
        admitted.next,
        TargetKind::Volume,
        write,
    )?;
    let authority = admitted.objects();
    let object = authority.locate(reference.key, reference.digest, true)?;
    let payload = object.read(admitted.member, super::volume_root_wire::LEN)?;
    let volume = super::volume_root_wire::Volume::decode(payload.as_slice()).map_err(|why| {
        pr_err!("ordinary member: {}\n", why);
        dirty()
    })?;
    if volume.generation != reference.generation {
        return Err(dirty());
    }
    // Only the immutable clean view keeps the receipt checked at attach.
    let clean_read_only = !write && admitted.intent.is_none()
        && admitted.prepared.is_none() && admitted.intent_repair.is_none();
    let graph = super::ordinary_volume::inspect(&authority, &volume, clean_read_only)?;
    pr_info!(
        "ordinary named volume map verified: generation={} bytes={} extents={}\n",
        volume.generation,
        volume.capacity,
        graph.extents.len()
    );
    let base = if write {
        let mut started = false;
        if admitted.has_split_inventory() {
            admitted.repair_split_inventory(&mut started)?;
            let settled = admit_pool_root(member, pool, true)?;
            if (settled.id, settled.epoch, settled.end, settled.next, settled.reserved)
                != (admitted.id, admitted.epoch, admitted.end, admitted.next, admitted.reserved)
                || settled.bytes.as_slice() != admitted.bytes.as_slice()
            {
                return Err(dirty());
            }
            admitted = settled;
        }
        admitted.initialize_empty_window(&mut started)?;
        if admitted
            .write
            .as_ref()
            .is_some_and(|cursor| cursor.requires_inventory())
        {
            // No upper disk has been registered. On any failure, return
            // without a writer; a later load must admit the persisted pair.
            admitted =
                rollover::promote_serial(admitted, pool, index_in_catalog, reference, &mut false)?;
        }
        Some(WriteBase::from_held(admitted, index_in_catalog, reference)?)
    } else {
        None
    };
    Ok((graph, base))
}
