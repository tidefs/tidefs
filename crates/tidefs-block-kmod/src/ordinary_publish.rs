// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Native block graph and read-view adapter to the ordinary Pool publisher.
use super::{
    ordinary_object::{Object, Objects},
    ordinary_volume::Verified,
    ordinary_write_graph::overwrite,
    pool_keys_wire,
    volume_root_wire::BLOCK,
    Member,
};
use crate::ordinary::publish::{self, WriteBase};
use kernel::{
    error::code,
    prelude::*,
    rbtree::{RBTree, RBTreeNode},
};

#[inline(never)]
pub(super) fn advance(
    member: &mut Member,
    base: &mut WriteBase,
    graph: &mut Verified,
    pages: &mut RBTree<u64, Object>,
    at: u64,
    data: &[u8; BLOCK as usize],
    started: &mut bool,
    window_full: &mut bool,
) -> Result<()> {
    let receipt_key = pool_keys_wire::placement_receipt_key(pool_keys_wire::canonical_root_key());
    let authority = Objects {
        index: &base.index,
        member,
        end: base.member_end,
        canonical_receipt_key: receipt_key,
        device: base.id.device_guid,
        epoch: base.placement_epoch,
        reserved: base.reserved,
    };
    let edit = overwrite(
        &authority,
        &graph.volume,
        base.reference.id,
        at,
        data,
        graph.usage,
    )?;
    let page = publish::publish(
        member,
        base,
        edit.objects.as_slice(),
        started,
        window_full,
        |framed| {
            let data_frame = framed.first().ok_or(code::EINVAL)?;
            let data_object = edit.objects.first().ok_or(code::EINVAL)?;
            RBTreeNode::new(
                at,
                Object::from_checked_frame(
                    data_frame.header,
                    data_frame.range,
                    data_object.reference.digest,
                ),
                GFP_KERNEL,
            )
        },
    )?;
    graph.volume = edit.volume;
    graph.usage = edit.usage;
    drop(pages.insert(page));
    Ok(())
}
