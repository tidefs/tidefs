// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Native block graph and read-view adapter to the ordinary Pool publisher.
use super::{
    ordinary_object::Object,
    ordinary_volume::Verified,
    ordinary_write_graph::overwrite,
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
    member: &Member,
    base: &mut WriteBase,
    graph: &mut Verified,
    pages: &mut RBTree<u64, Object>,
    at: u64,
    data: &[u8; BLOCK as usize],
    started: &mut bool,
) -> Result<()> {
    let authority = base.objects(member);
    let edit = overwrite(
        &authority,
        &graph.volume,
        base.reference.id,
        at,
        data,
        graph.usage,
    )?;
    let objects = edit.objects.as_slice();
    let prepare_page = |framed: &[crate::ordinary::frame::Frame<'_>]| {
        let data_frame = framed.first().ok_or(code::EINVAL)?;
        let data_object = objects.first().ok_or(code::EINVAL)?;
        RBTreeNode::new(
            at,
            Object::from_checked_frame(
                data_frame.header,
                data_frame.range,
                data_object.reference.digest,
            ),
            GFP_KERNEL,
        )
    };
    let mut unfunded = None;
    let first = publish::publish(member, base, objects, started, &mut unfunded, prepare_page);
    let page = if let Some(credit) = unfunded {
        debug_assert!(!*started);
        super::ordinary_rollover::rotate_quoted(
            member,
            base,
            started,
            credit,
            super::ordinary_retirement::project,
        )?;
        *started = false;
        publish::publish(member, base, objects, started, &mut None, prepare_page)?
    } else {
        first?
    };
    graph.volume = edit.volume;
    graph.usage = edit.usage;
    drop(pages.insert(page));
    Ok(())
}
