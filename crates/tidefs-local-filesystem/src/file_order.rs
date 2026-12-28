// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Order semantic work against earlier unaccepted requests and the exact
//! accepted dirty projections. Never infer acceptance from the completion
//! of input copy, a reply still in a queue, or a worker becoming readable.
use crate::{HostedClose, HostedMetadata, HostedSync, InodeId, SharedPoolDatasetOwner};

#[derive(Clone, Copy)]
pub enum FileIntent<'a> {
    Buffered,
    Exclusive,
    Close(Option<&'a HostedClose>),
    Sync(SyncStage<'a>),
}

#[derive(Clone, Copy)]
pub enum SyncStage<'a> {
    /// A full sync of an already ready file may propose a cut across an
    /// earlier uncommitted install. This never permits a guarded append.
    Fresh,
    Prepare,
    Ordered,
    Pending(&'a HostedSync),
}

pub enum NamespaceIntent<'a> {
    Rename(&'a tidefs_vfs_engine::LocalRename),
    Metadata(&'a HostedMetadata),
    Barrier,
}

impl NamespaceIntent<'_> {
    pub fn touches(&self, inode: InodeId) -> bool {
        match self {
            Self::Rename(edit) => edit.source.inode_id == inode
                || edit.target.is_some_and(|row| row.inode_id == inode)
                || edit.old_parent == inode || edit.new_parent == inode,
            Self::Metadata(edit) => edit.affects(inode.get()),
            Self::Barrier => false,
        }
    }
}

#[derive(PartialEq, Eq)]
pub enum Dispatch {
    Wait,
    Prepare,
    Apply,
    ProposeBefore(InodeId),
}

impl SharedPoolDatasetOwner {
    /// The caller retains every borrowed operation and still owns handle
    /// release. This is a dependency decision, not a mutable Pool grant.
    pub fn order_file<'a>(&self, inode: InodeId, request: FileIntent<'a>,
        earlier: impl Iterator<Item = (InodeId, FileIntent<'a>)>,
        boundaries: impl Iterator<Item = NamespaceIntent<'a>>,
        namespace: Option<&HostedSync>, projected: bool,
    ) -> Dispatch {
        use Dispatch::*;
        use FileIntent::*;
        use SyncStage::{Fresh, Pending};
        let mut installing = None;
        let mut dependencies = 0;
        let mut barriers = 0;
        let mut frozen = true;
        for (id, effect) in earlier {
            if id == inode { return Wait; }
            if matches!(effect, Buffered) { continue; }
            dependencies += 1;
            if let Close(Some(job)) = effect {
                if job.preparing_file() { installing = Some(id); }
            }
            if let Sync(stage) = effect {
                barriers += 1;
                frozen &= matches!(stage, Pending(work) if work.selecting());
            }
        }
        let mut cuts = 0;
        let mut plain_boundary = true;
        for cut in boundaries {
            if cut.touches(inode) { return Wait; }
            cuts += 1;
            plain_boundary &= matches!(cut, NamespaceIntent::Barrier);
        }
        // A disjoint sync, including one issued by a *later* caller, may
        // already be materializing an older version of this very inode.
        if matches!(request, Buffered) {
            return if projected || matches!(self.dependencies.file_admission(self.dataset),
                tidefs_pool_runtime::FileAdmission::Wait) { Wait } else { Apply };
        }
        // A live indivisible drain owns the group, not every request on
        // this receiver. Let an existing publisher collect; park fresh
        // root/close work without imposing this on ordinary CLOSE/SELECT.
        if self.dependencies.materializing(self.dataset)
            && !matches!(request, Sync(Pending(_))) { return Wait; }
        let selecting = || self.host_io().is_some_and(|host| host.transactions().checkpoint_active());
        let sealed_namespace = || cuts == 1 && namespace.is_some_and(HostedSync::selecting);
        if let Sync(stage) = request {
            if cuts == 0 {
                if matches!(stage, Pending(_)) || dependencies == 0 { return Apply; }
                if dependencies == 1 && matches!(stage, Fresh) {
                    if let Some(held) = installing { return ProposeBefore(held); }
                }
            }
            if matches!(stage, Fresh | SyncStage::Prepare) && selecting()
                && ((dependencies == 1 && cuts == 0 && barriers == 1 && frozen)
                    || (dependencies == 0 && plain_boundary && sealed_namespace()))
            { return Prepare; }
            return Wait;
        }
        if matches!(request, Close(_)) && selecting() {
            return if frozen && (cuts == 0 || sealed_namespace()) { Apply } else { Wait };
        }
        if cuts == 0 && barriers == 0 { Apply } else { Wait }
    }
}
