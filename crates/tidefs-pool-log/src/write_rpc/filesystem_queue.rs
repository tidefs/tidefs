// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::filesystem_apply::{Edit, EditRequest};
use tidefs_delegation_rpc::{
    authority::{WriteOutcome, WriteStatus},
    GrantOffer, Holder, Use,
};
use tidefs_local_member::{DirectoryEntries, NamedFile};
use tokio::time::{sleep_until, timeout_at, Instant};

struct ElectionWait {
    offsets_ms: &'static [u64],
    limit: Duration,
}

const STANDARD_WAIT: ElectionWait = ElectionWait {
    offsets_ms: &[250, 1_750, 2_500],
    limit: LIMIT,
};
// One extra native setup sweep, bounded by the same deadline.
const NATIVE_MOUNT_WAIT: ElectionWait = ElectionWait {
    offsets_ms: &[250, 1_750, 2_500, 2_800],
    limit: LIMIT,
};
// Only the read-only, zero-byte check before overwrite or resize waits
// through another split. Keep every other observation and edit on its limit.
const BEFORE_EDIT_WAIT: ElectionWait = ElectionWait {
    offsets_ms: &[250, 1_750, 2_500, 4_000],
    limit: Duration::from_millis(4_500),
};

/// A failed sync identifies the phase that produced the original I/O error.
#[derive(Debug)]
pub enum FilesystemSyncError {
    /// The saved edit did not complete confirmation.
    ConfirmEdit(io::Error),
    /// The final observation did not confirm a fresh majority.
    Barrier(io::Error),
}

impl From<FilesystemSyncError> for io::Error {
    fn from(error: FilesystemSyncError) -> Self {
        match error {
            FilesystemSyncError::ConfirmEdit(error) | FilesystemSyncError::Barrier(error) => error,
        }
    }
}

struct SweepFailure {
    error: io::Error,
    closures: u8,
    only_interruptions: bool,
}

impl SweepFailure {
    fn new() -> Self {
        Self {
            error: denied(),
            closures: 0,
            only_interruptions: true,
        }
    }

    // Each slot occurs once. A follower can close without answering
    // during an election. This is a reason to wait, not a vote.
    fn record(&mut self, error: io::Error) {
        use io::ErrorKind::{BrokenPipe, ConnectionReset, UnexpectedEof};
        self.only_interruptions &= interrupted(&error);
        if matches!(error.kind(), UnexpectedEof | ConnectionReset | BrokenPipe) {
            self.closures += 1;
        }
        self.error = error;
    }
}

impl From<io::Error> for SweepFailure {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            closures: 0,
            only_interruptions: false,
        }
    }
}

struct Pending {
    seq: Nz,
    before: [u8; 32],
    edit: PendingEdit,
}

enum PendingEdit {
    Rename(Vec<u8>, Vec<u8>),
    Resize {
        inode: Nz,
        size: u64,
    },
    Overwrite {
        inode: Nz,
        offset: u64,
        bytes: Vec<u8>,
    },
}

impl PendingEdit {
    fn new(edit: Edit<'_>) -> Self {
        match edit {
            Edit::Rename(from, to) => Self::Rename(from.to_vec(), to.to_vec()),
            Edit::Resize { inode, size } => Self::Resize { inode, size },
            Edit::Overwrite {
                inode,
                offset,
                bytes,
            } => Self::Overwrite {
                inode,
                offset,
                bytes: bytes.to_vec(),
            },
        }
    }
    fn edit(&self) -> Edit<'_> {
        match self {
            Self::Rename(from, to) => Edit::Rename(from, to),
            Self::Resize { inode, size } => Edit::Resize {
                inode: *inode,
                size: *size,
            },
            Self::Overwrite {
                inode,
                offset,
                bytes,
            } => Edit::Overwrite {
                inode: *inode,
                offset: *offset,
                bytes,
            },
        }
    }
}

/// One pinned attachment. An ambiguous write preserves its exact operands;
/// read, new write, and clean return all fail until that request is resolved.
pub struct FilesystemQueue<'a> {
    client: &'a Client,
    holder: &'a Holder,
    pin: Use<'a>,
    offer: GrantOffer,
    root: [u8; 32],
    seq: Option<Nz>,
    voter: u64,
    pending: Option<Pending>,
    first_failed_route: Option<(u64, io::ErrorKind, Option<&'static str>)>,
}

impl Client {
    pub fn attach_filesystem_queue<'a>(
        &'a self,
        holder: &'a Holder,
        offer: GrantOffer,
        first: u64,
    ) -> io::Result<FilesystemQueue<'a>> {
        self.holder_scope(holder)?;
        index(first)?;
        if !self.domain.filesystem {
            return Err(denied());
        }
        let pin = holder.attach_writer(offer).map_err(|_| denied())?;
        Ok(FilesystemQueue {
            client: self,
            holder,
            pin,
            offer,
            root: offer.view.root_digest,
            seq: Some(Nz::MIN),
            voter: first,
            pending: None,
            first_failed_route: None,
        })
    }
}

impl FilesystemQueue<'_> {
    /// Resource scope from the authenticated queue, never a caller-selected alias.
    pub fn dataset_identity(&self) -> ([u8; 16], [u8; 16]) {
        (self.client.domain.pool, self.client.domain.dataset)
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Diagnostic for the most recent observation or edit. A later voter
    /// can still succeed. Use only alongside the actual result, never to
    /// decide whether to retry or release the grant.
    pub fn first_failed_route(&self) -> Option<(u64, io::ErrorKind)> {
        self.first_failed_route.map(|(id, kind, _)| (id, kind))
    }

    /// Only edit routes have a phase. A send or reply error cannot say
    /// whether the voter applied the edit.
    pub fn first_failed_edit_phase(&self) -> Option<&'static str> {
        self.first_failed_route?.2
    }

    fn open(&self) -> io::Result<()> {
        if self.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.check_writer()
    }

    fn check_writer(&self) -> io::Result<()> {
        self.pin
            .publish_writer_observation(|| ())
            .map_err(|_| denied())
    }

    pub async fn observe<T>(
        &mut self,
        req: FilesystemObservation<'_>,
        publish: impl FnOnce(FilesystemResult) -> T,
    ) -> io::Result<T> {
        self.first_failed_route = None;
        self.observe_once(req, false, publish)
            .await
            .map_err(|e| e.error)
    }

    async fn observe_once<T>(
        &mut self,
        req: FilesystemObservation<'_>,
        require_refused: bool,
        publish: impl FnOnce(FilesystemResult) -> T,
    ) -> Result<T, SweepFailure> {
        self.open()?;
        let mut publish = Some(publish);
        let mut failure = SweepFailure::new();
        let mut preferred_refused = false;
        for id in voter_slots(self.voter)? {
            let got = self
                .client
                .observe_filesystem_pinned(id, &self.pin, self.root, req, |data| {
                    publish.take().unwrap()(data)
                })
                .await;
            match got {
                Ok(v) => {
                    self.voter = id;
                    return Ok(v);
                }
                Err(e) => {
                    self.first_failed_route.get_or_insert((id, e.kind(), None));
                    if publish.is_none() {
                        return Err(e.into());
                    }
                    if id == self.voter {
                        preferred_refused = e.kind() == io::ErrorKind::ConnectionRefused;
                    }
                    failure.record(e);
                }
            }
        }
        // A mounted path check or read also needs a refusal at the last
        // serving voter. Broken streams alone don't qualify.
        if require_refused && !preferred_refused {
            return Err(failure.error.into());
        }
        Err(failure)
    }

    pub async fn rename(&mut self, from: &[u8], to: &[u8]) -> io::Result<()> {
        self.submit(Edit::Rename(from, to)).await
    }

    pub async fn overwrite(&mut self, inode: Nz, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.submit(Edit::Overwrite {
            inode,
            offset,
            bytes,
        })
        .await
    }

    pub async fn resize(&mut self, inode: Nz, size: u64) -> io::Result<()> {
        self.submit(Edit::Resize { inode, size }).await
    }

    async fn submit(&mut self, req: Edit<'_>) -> io::Result<()> {
        self.first_failed_route = None;
        if !req.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if let Some(p) = &self.pending {
            if p.edit.edit() != req {
                return Err(io::ErrorKind::WouldBlock.into());
            }
        } else {
            self.open()?;
        }
        let reply = self.edit_once(Some(req)).await.map_err(|e| e.error)?;
        if self.accept_pending(reply)? == WriteStatus::NoSpace {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }

    /// Recover only an already selected request. A sync may complete an
    /// ambiguous earlier edit, but it does not allocate an operation ID.
    /// Report a definitive refusal before the independent barrier: even if
    /// that barrier fails, the rejected edit is no longer pending.
    pub async fn sync(&mut self, on_refused: impl FnOnce()) -> Result<(), FilesystemSyncError> {
        self.sync_until_barrier_stop(on_refused, std::future::pending())
            .await
            .map(|_| ())
    }

    /// Confirm any saved edit first, then race only the read-only barrier
    /// against stop. Return false on stop, not a successful sync receipt.
    pub async fn sync_until_barrier_stop(
        &mut self,
        on_refused: impl FnOnce(),
        stop: impl std::future::Future<Output = io::Result<()>>,
    ) -> Result<bool, FilesystemSyncError> {
        let start = Instant::now();
        if self.confirm_pending(start).await.map_err(FilesystemSyncError::ConfirmEdit)?
            == Some(WriteStatus::NoSpace)
        {
            on_refused();
        }
        tokio::select! {
            biased;
            stopped = stop => stopped.map(|()| false),
            result = self.observe_through_election(start, FilesystemObservation::Barrier, false) => {
                result.map(|_| true)
            }
        }
        .map_err(FilesystemSyncError::Barrier)
    }

    async fn confirm_pending(&mut self, start: Instant) -> io::Result<Option<WriteStatus>> {
        if !self.pending() {
            return Ok(None);
        }
        let reply = self.through_election(start, STANDARD_WAIT, async |q| {
            q.check_writer()?;
            q.edit_once(None).await
        }).await?;
        self.accept_pending(reply).map(Some)
    }

    /// Confirm only a previously dispatched edit after the FUSE channel closes.
    /// A definitive refusal also settles the edit. This does not report a
    /// successful sync to the old caller or release the grant.
    pub async fn confirm_stopped_fuse_edit(&mut self) -> io::Result<()> {
        self.confirm_pending(Instant::now()).await.map(|_| ()).map_err(|error| {
            self.unresolved_edit().unwrap_or(error)
        })
    }

    /// Retry a retained read only through a likely leader loss. Metadata
    /// observations still get a single sweep.
    pub async fn read_range(
        &mut self,
        inode: Nz,
        offset: u64,
        size: u32,
    ) -> io::Result<FilesystemResult> {
        let request = FilesystemObservation::Inode {
            inode,
            offset,
            size,
        };
        if size == 0 {
            return self.observe(request, |result| result).await;
        }
        self.observe_through_election(Instant::now(), request, true)
            .await
    }

    /// Resolve a mounted name, including absence, through a bounded election wait.
    pub async fn lookup(&mut self, name: &[u8]) -> io::Result<FilesystemResult> {
        self.observe_through_election(Instant::now(), FilesystemObservation::Lookup(name), true)
            .await
    }

    /// Check both names in one mounted view before submitting a new rename.
    pub async fn rename_operands(&mut self, from: &[u8], to: &[u8]) -> io::Result<[Option<Nz>; 2]> {
        match self
            .observe_through_election(
                Instant::now(),
                FilesystemObservation::RenameCheck { from, to },
                true,
            )
            .await?
        {
            FilesystemResult::RenameOperands(pair) => Ok(pair),
            _ => Err(denied()),
        }
    }

    /// Capture the current directory after a fresh majority, never from an older handle.
    pub async fn capture_directory(&mut self) -> io::Result<DirectoryEntries> {
        match self
            .observe_through_election(Instant::now(), FilesystemObservation::Directory, true)
            .await?
        {
            FilesystemResult::Directory(rows) => Ok(rows),
            _ => Err(denied()),
        }
    }

    /// Check the view before guest startup or for mounted directory operations.
    pub async fn check_mounted_view(&mut self) -> io::Result<()> {
        self.observe_through_election(Instant::now(), FilesystemObservation::Barrier, true)
            .await
            .map(|_| ())
    }

    /// Verify a fresh quorum view before attaching a native FUSE mount.
    pub async fn check_native_mount_view(&mut self) -> io::Result<()> {
        self.observe_with_wait(
            Instant::now(),
            FilesystemObservation::Barrier,
            true,
            NATIVE_MOUNT_WAIT,
        )
        .await
        .map(|_| ())
    }

    /// Check the inode before an overwrite or resize. No operation ID or
    /// pending edit is created while waiting for a verified inode.
    pub async fn inode_before_edit(&mut self, inode: Nz) -> io::Result<Option<NamedFile>> {
        self.observe_inode(inode, false, BEFORE_EDIT_WAIT).await
    }

    /// Verify the inode for mounted attributes or ordinary open, without an edit.
    pub async fn mounted_inode(&mut self, inode: Nz) -> io::Result<Option<NamedFile>> {
        self.observe_inode(inode, true, STANDARD_WAIT).await
    }

    async fn observe_inode(
        &mut self,
        inode: Nz,
        require_refused: bool,
        wait: ElectionWait,
    ) -> io::Result<Option<NamedFile>> {
        let request = FilesystemObservation::Inode {
            inode,
            offset: 0,
            size: 0,
        };
        match self
            .observe_with_wait(Instant::now(), request, require_refused, wait)
            .await?
        {
            FilesystemResult::File(file, _) => Ok(Some(file)),
            FilesystemResult::Absent => Ok(None),
            FilesystemResult::Directory(_) | FilesystemResult::RenameOperands(_) => Err(denied()),
        }
    }

    async fn observe_through_election(
        &mut self,
        start: Instant,
        request: FilesystemObservation<'_>,
        require_refused: bool,
    ) -> io::Result<FilesystemResult> {
        self.observe_with_wait(start, request, require_refused, STANDARD_WAIT)
            .await
    }

    async fn observe_with_wait(
        &mut self,
        start: Instant,
        request: FilesystemObservation<'_>,
        require_refused: bool,
        wait: ElectionWait,
    ) -> io::Result<FilesystemResult> {
        self.through_election(start, wait, async |q| {
            q.observe_once(request, require_refused, |result| result)
                .await
        })
        .await
    }

    // Both phases of a sync use the same start. Each gets its initial
    // sweep, but a recheck slot used for recovery has passed by the time
    // the barrier starts. Neither phase counts failed routes as votes.
    async fn through_election<T>(
        &mut self,
        start: Instant,
        wait: ElectionWait,
        mut sweep: impl AsyncFnMut(&mut Self) -> Result<T, SweepFailure>,
    ) -> io::Result<T> {
        self.first_failed_route = None;
        let deadline = start + wait.limit;
        let mut failure = match sweep(self).await {
            Ok(result) => return Ok(result),
            Err(failure) => failure,
        };
        // Skip missed slots rather than bunching probes after a slow sweep.
        for &offset in wait.offsets_ms {
            let wake = start + Duration::from_millis(offset);
            if !failure.only_interruptions || failure.closures < 2 || wake >= deadline {
                break;
            }
            if Instant::now() >= wake {
                continue;
            }
            sleep_until(wake).await;
            if Instant::now() >= deadline {
                break;
            }
            match timeout_at(deadline, sweep(self)).await {
                Ok(Ok(result)) if Instant::now() < deadline => return Ok(result),
                Ok(Err(next)) => failure = next,
                _ => return Err(io::ErrorKind::TimedOut.into()),
            }
        }
        Err(failure.error)
    }

    // Sync supplies no operands: it can only resend a saved request.
    async fn edit_once(
        &mut self,
        new: Option<Edit<'_>>,
    ) -> Result<(u64, WriteOutcome), SweepFailure> {
        let (seq, before, edit, mut vacant) = match &mut self.pending {
            Some(p) => (p.seq, p.before, p.edit.edit(), None),
            slot @ None => (
                self.seq.ok_or_else(denied)?,
                self.root,
                new.ok_or_else(denied)?,
                Some(slot),
            ),
        };
        let request = EditRequest::from_holder(self.holder, self.offer.serial, seq, before, edit);
        let mut failure = SweepFailure::new();
        for id in voter_slots(self.voter)? {
            match self
                .client
                .send_filesystem_edit(id, &request, || {
                    // The first send can be interrupted after delivering bytes.
                    // No later route or cancellation can undo this selection.
                    if let Some(slot) = vacant.take() {
                        *slot = Some(Pending {
                            seq,
                            before,
                            edit: PendingEdit::new(edit),
                        });
                    }
                })
                .await
            {
                Ok(reply) => return Ok((id, reply)),
                Err(e) => {
                    self.first_failed_route
                        .get_or_insert((id, e.error.kind(), Some(e.phase)));
                    failure.record(e.error);
                }
            }
        }
        Err(failure)
    }

    fn accept_pending(&mut self, (id, reply): (u64, WriteOutcome)) -> io::Result<WriteStatus> {
        let p = self.pending.as_ref().unwrap();
        match reply.status {
            WriteStatus::Written
                if (!matches!(p.edit, PendingEdit::Rename(..)) || reply.root != p.before)
                    && reply.root != [0; 32] =>
            {
                self.root = reply.root;
            }
            WriteStatus::NoSpace if reply.root == p.before => (),
            _ => {
                let e = denied();
                self.first_failed_route
                    .get_or_insert((id, e.kind(), Some("decision check")));
                return Err(e);
            }
        }
        self.seq = p.seq.checked_add(1);
        self.pending = None;
        self.voter = id;
        self.open()?;
        Ok(reply.status)
    }

    fn unresolved_edit(&self) -> Option<io::Error> {
        let pending = self.pending.as_ref()?;
        let edit = match &pending.edit {
            PendingEdit::Rename(..) => "rename",
            PendingEdit::Resize { .. } => "resize",
            PendingEdit::Overwrite { .. } => "overwrite",
        };
        let kind = io::ErrorKind::WouldBlock;
        Some(io::Error::new(
            kind,
            format!("{kind}: {edit} outcome unresolved; writer grant not returned"),
        ))
    }

    /// Use only after the consumer has stopped. Unknown writes keep the
    /// lifetime pin and never start a return. The holder's return procedure
    /// must confirm a committed release index for this exact grant.
    pub async fn finish_quiesced(
        self,
        return_grant: impl AsyncFnOnce(&Client, &Holder, GrantOffer, u64) -> io::Result<u64>,
    ) -> io::Result<u64> {
        if let Some(error) = self.unresolved_edit() {
            return Err(error);
        }
        self.pin.retire_and_complete().map_err(|_| denied())?;
        return_grant(self.client, self.holder, self.offer, self.voter).await
    }
}
