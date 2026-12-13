// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::filesystem_apply::Edit;
use tidefs_delegation_rpc::{authority::WriteStatus, GrantOffer, Holder, Use};

struct ObservationFailure {
    error: io::Error,
    election_possible: bool,
}

impl From<io::Error> for ObservationFailure {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            election_possible: false,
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
    first_failed_route: Option<(u64, io::ErrorKind)>,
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
    /// Identity of the root named by the next observation, not proof it is
    /// still selected. A user of retained bytes must confirm that observation.
    pub fn observation_root(&self) -> [u8; 32] {
        self.root
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Diagnostic for the most recent observation or edit. A later voter
    /// can still succeed. Use only alongside the actual result, never to
    /// decide whether to retry or release the grant.
    pub fn first_failed_route(&self) -> Option<(u64, io::ErrorKind)> {
        self.first_failed_route
    }

    fn open(&self) -> io::Result<()> {
        if self.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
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
        self.observe_once(req, publish).await.map_err(|e| e.error)
    }

    async fn observe_once<T>(
        &mut self,
        req: FilesystemObservation<'_>,
        publish: impl FnOnce(FilesystemResult) -> T,
    ) -> Result<T, ObservationFailure> {
        self.open()?;
        let mut publish = Some(publish);
        let mut only_interruptions = true;
        let mut closures = 0;
        let mut err = denied();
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
                    self.first_failed_route.get_or_insert((id, e.kind()));
                    if publish.is_none() {
                        return Err(e.into());
                    }
                    only_interruptions &= interrupted(&e);
                    // Each slot occurs once. A follower can close without
                    // answering during an election. This is not a vote.
                    use io::ErrorKind::{BrokenPipe, ConnectionReset, UnexpectedEof};
                    if matches!(e.kind(), UnexpectedEof | ConnectionReset | BrokenPipe) {
                        closures += 1;
                    }
                    err = e;
                }
            }
        }
        Err(ObservationFailure {
            error: err,
            election_possible: only_interruptions && closures >= 2,
        })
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
            let seq = self.seq.ok_or_else(denied)?;
            self.pending = Some(Pending {
                seq,
                before: self.root,
                edit: PendingEdit::new(req),
            });
        }
        self.resolve_pending().await
    }

    /// Recover only an already selected request. A sync may complete an
    /// ambiguous earlier edit, but it does not allocate an operation ID.
    /// Report a definitive refusal before the independent barrier: even if
    /// that barrier fails, the rejected edit is no longer pending.
    pub async fn sync(&mut self, on_refused: impl FnOnce()) -> io::Result<()> {
        if self.pending.is_some() {
            self.first_failed_route = None;
            match self.resolve_pending().await {
                Ok(()) => (),
                // A transport error alone cannot confirm NoSpace.
                Err(e) if e.kind() == io::ErrorKind::StorageFull && self.pending.is_none() => {
                    on_refused();
                }
                Err(e) => return Err(e),
            }
        }
        self.observe_through_election(FilesystemObservation::Barrier)
            .await
            .map(|_| ())
    }

    /// Check the current size before one overwrite. No operation ID or
    /// pending edit is created while waiting for a verified inode.
    pub async fn size_before_overwrite(&mut self, inode: Nz) -> io::Result<Option<u32>> {
        let request = FilesystemObservation::Inode {
            inode,
            offset: 0,
            size: 0,
        };
        match self.observe_through_election(request).await? {
            FilesystemResult::File(file, _) => Ok(Some(file.size)),
            FilesystemResult::Absent => Ok(None),
            FilesystemResult::Directory(_) => Err(denied()),
        }
    }

    async fn observe_through_election(
        &mut self,
        request: FilesystemObservation<'_>,
    ) -> io::Result<FilesystemResult> {
        // Keep the first sweep's existing per-route timeouts. Additional
        // sweeps share one call budget starting before that first sweep.
        use tokio::time::{sleep_until, timeout_at, Instant};
        self.first_failed_route = None;
        let start = Instant::now();
        let deadline = start + LIMIT;
        let mut failure = match self.observe_once(request, |result| result).await {
            Ok(result) => return Ok(result),
            Err(failure) => failure,
        };
        // Allow a quick reconnect, then a normal election and a split vote.
        // Skip missed slots rather than bunching probes after a slow sweep.
        for offset in [250, 1_750, 2_500] {
            let wake = start + Duration::from_millis(offset);
            if !failure.election_possible || wake >= deadline {
                break;
            }
            if Instant::now() >= wake {
                continue;
            }
            sleep_until(wake).await;
            if Instant::now() >= deadline {
                break;
            }
            match timeout_at(deadline, self.observe_once(request, |result| result)).await {
                Ok(Ok(result)) if Instant::now() < deadline => return Ok(result),
                Ok(Err(next)) => failure = next,
                _ => return Err(io::ErrorKind::TimedOut.into()),
            }
        }
        Err(failure.error)
    }

    async fn resolve_pending(&mut self) -> io::Result<()> {
        let p = self.pending.as_ref().unwrap();
        let mut err = denied();
        for id in voter_slots(self.voter)? {
            match self
                .client
                .send_filesystem_edit(
                    id,
                    self.holder,
                    self.offer.serial,
                    p.seq,
                    p.before,
                    p.edit.edit(),
                )
                .await
            {
                Ok(reply)
                    if reply.status == WriteStatus::Written
                        && (!matches!(p.edit, PendingEdit::Rename(..))
                            || reply.root != p.before)
                        && reply.root != [0; 32] =>
                {
                    self.root = reply.root;
                    self.seq = p.seq.checked_add(1);
                    self.pending = None;
                    self.voter = id;
                    return self.open();
                }
                Ok(reply) if reply.status == WriteStatus::NoSpace && reply.root == p.before => {
                    self.seq = p.seq.checked_add(1);
                    self.pending = None;
                    self.voter = id;
                    self.open()?;
                    return Err(io::ErrorKind::StorageFull.into());
                }
                // An authenticated negative reply is not a new local root.
                Ok(_) => {
                    let e = denied();
                    self.first_failed_route.get_or_insert((id, e.kind()));
                    return Err(e);
                }
                Err(e) => {
                    self.first_failed_route.get_or_insert((id, e.kind()));
                    err = e;
                }
            }
        }
        Err(err)
    }

    /// Use only after the consumer has stopped. Unknown writes keep the
    /// lifetime pin and never start a return. The holder's return procedure
    /// must confirm a committed release index for this exact grant.
    pub async fn finish_unmounted(
        self,
        return_grant: impl AsyncFnOnce(&Client, &Holder, GrantOffer, u64) -> io::Result<u64>,
    ) -> io::Result<()> {
        if let Some(pending) = &self.pending {
            // Report the unresolved operation, not its operands or an
            // earlier transport error. No grant return has started.
            let edit = match &pending.edit {
                PendingEdit::Rename(..) => "rename",
                PendingEdit::Resize { .. } => "resize",
                PendingEdit::Overwrite { .. } => "overwrite",
            };
            let kind = io::ErrorKind::WouldBlock;
            return Err(io::Error::new(
                kind,
                format!("{kind}: {edit} outcome unresolved; writer grant not returned"),
            ));
        }
        self.pin.retire_and_complete().map_err(|_| denied())?;
        return_grant(self.client, self.holder, self.offer, self.voter)
            .await
            .map(|_| ())
    }
}
