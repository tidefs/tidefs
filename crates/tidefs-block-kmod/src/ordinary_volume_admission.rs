// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Join one verified Pool root to the ordinary block geometry and publisher.
use super::{dirty, ordinary_volume::Verified, unsupported, Member};
use crate::ordinary::{
    catalog::{self, TargetKind},
    publish::WriteBase,
    receipt::admit_pool_root,
};
use kernel::prelude::*;

#[inline(never)]
pub(super) fn check(
    member: &Member,
    pool: &str,
    name: &str,
    write: bool,
) -> Result<(Verified, Option<WriteBase>)> {
    let admitted = admit_pool_root(member, pool, write)?;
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
    let publication = match admitted.write.as_ref() {
        Some(_) if write => Some(volume_publication_offsets(
            admitted.bytes.as_slice(),
            index_in_catalog,
        )?),
        None if !write => None,
        _ => return Err(dirty()),
    };
    let (extents, usage) = super::ordinary_volume::inspect(&authority, &volume)?;
    pr_info!(
        "ordinary named volume map verified: generation={} bytes={} extents={}\n",
        volume.generation,
        volume.capacity,
        extents.len()
    );
    let base = admitted
        .write
        .zip(publication)
        .map(|(w, (row, frontier))| WriteBase {
            id: admitted.id,
            placement_epoch: admitted.epoch,
            window_epoch: w.window_epoch,
            span: w.span,
            stop: w.stop,
            append_end: w.append_end,
            space_end: w.space_end,
            member_end: admitted.end,
            next: admitted.next,
            records: w.records,
            choice: w.choice,
            reference,
            row,
            frontier,
            pool_root: admitted.bytes,
            index: admitted.index,
            reserved: admitted.reserved,
            last_used_generation: admitted.reserved,
        });
    Ok((
        Verified {
            volume,
            extents,
            usage,
        },
        base,
    ))
}

#[inline(never)]
fn volume_publication_offsets(bytes: &[u8], index: usize) -> Result<(usize, usize)> {
    let root = super::pool_root_wire::Root::decode(bytes).map_err(|_| dirty())?;
    root.singleton_volume_offsets(index).ok_or_else(unsupported)
}
