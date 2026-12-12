// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Join one verified Pool root to the ordinary block geometry and publisher.
use super::{
    dirty,
    ordinary_volume::Verified,
    raw_receipt_wire::{BlockStoreIdentity, Choice},
    raw_span_wire, unsupported, Member,
};
use crate::ordinary::{
    catalog::{self, TargetKind},
    object::Index,
    receipt::admit_pool_root,
};
use kernel::prelude::*;

// Keep the exhaustive raw scan and proof separate from the graph walk:
// kernel stacks must not hold both passes' scratch at once.
pub(super) struct WriteBase {
    pub(super) id: BlockStoreIdentity,
    pub(super) placement_epoch: u64,
    pub(super) window_epoch: u64,
    pub(super) span: raw_span_wire::Selector,
    pub(super) stop: u64,
    pub(super) append_end: u64,
    pub(super) member_end: u64,
    pub(super) space_end: u64,
    pub(super) next: u64,
    pub(super) records: usize,
    pub(super) choice: Choice,
    pub(super) reference: super::pool_root_wire::Dataset,
    pub(super) row: usize,
    pub(super) frontier: usize,
    pub(super) pool_root: KVVec<u8>,
    pub(super) index: Index,
    pub(super) reserved: u64,
    // Volatile within exclusive custody. On admission, skip every value
    // covered by the last authenticated on-media high-water mark.
    pub(super) last_used_generation: u64,
}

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
