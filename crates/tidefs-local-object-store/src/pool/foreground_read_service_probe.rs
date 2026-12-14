// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable Linux byte transport. The provider cannot grant read authority.
use super::checkpoint_service_probe::{
    invalid, member_id, receive, send, serve_bounded, Reservation,
};
use super::{verify_detached_payload, PlacementReceipt, PreparedMemberReads, PreparedReadReceipt};
use crate::Result;
use rustix::fs::{fcntl_add_seals, fcntl_get_seals, memfd_create, MemfdFlags, OFlags, SealFlags};
use rustix::net::RecvFlags;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::Path;

const MAX_SPANS: usize = 16;
const MAX_FRAME_BYTES: u64 = 2 * 1024 * 1024 + 16 * 1024;
const REQUEST: usize = 34 + 16 * MAX_SPANS;
const RESPONSE: usize = 33;
const SEALED: SealFlags = SealFlags::WRITE
    .union(SealFlags::GROW)
    .union(SealFlags::SHRINK)
    .union(SealFlags::SEAL);

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum ReadProbe {
    Fetch = 0,
    Hold = 1,
    Damage = 2,
    HoldAfterReplyLoss = 3,
}

pub struct ReadInFlight {
    peer: OwnedFd,
    request: [u8; REQUEST],
    custody: File,
    plan: PreparedMemberReads,
    remaining: u64,
}

impl PreparedMemberReads {
    /// Accept only preobserved singleton receipts. The owner retains the
    /// lease and every expected frame; no index or digest goes to the worker.
    pub fn submit_foreground_read(
        self,
        reservation: Reservation,
        mode: ReadProbe,
    ) -> Result<ReadInFlight> {
        use crate::StoreError;
        let io = |error| StoreError::Io {
            operation: "submit remote member read",
            path: "(private service)".into(),
            source: error,
        };
        if self.plans.is_empty()
            || self.plans.len() * 2 > MAX_SPANS
            || self
                .plans
                .iter()
                .any(|plan| !matches!(plan.receipt, PreparedReadReceipt::Observed(_)))
        {
            return Err(StoreError::InvalidOptions {
                reason: "remote read requires a bounded, observed singleton plan",
            });
        }
        let mut request = [0; REQUEST];
        request[0] = mode as u8;
        request[1..17].copy_from_slice(&rand::random::<[u8; 16]>());
        let member = self.lease.remote_member();
        let id = member_id(member).map_err(io)?;
        request[17..33].copy_from_slice(&id);
        request[33] = (self.plans.len() * 2) as u8;
        let mut remaining = 0_u64;
        let records = self
            .plans
            .iter()
            .flat_map(|plan| [&plan.payload, &plan.copy]);
        for (pair, row) in request[34..].chunks_exact_mut(16).zip(records) {
            let (start, len) = self.lease.remote_frame(row)?;
            pair[..8].copy_from_slice(&start.to_le_bytes());
            pair[8..].copy_from_slice(&len.to_le_bytes());
            remaining += len;
        }
        if remaining > MAX_FRAME_BYTES {
            return Err(StoreError::InvalidOptions {
                reason: "remote read exceeds byte grant",
            });
        }
        let read_only = File::open(format!("/proc/self/fd/{}", member.as_raw_fd())).map_err(io)?;
        if member_id(&read_only).map_err(io)? != id {
            return Err(io(invalid("remote reader member changed")));
        }
        let (custody, lease) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
            .map_err(|err| io(err.into()))?;
        send(
            reservation.0.as_fd(),
            &request,
            &[read_only.as_fd(), lease.as_fd()],
        )
        .map_err(io)?;
        Ok(ReadInFlight {
            peer: reservation.0,
            request,
            custody: File::from(custody),
            plan: self,
            remaining,
        })
    }
}

impl ReadInFlight {
    pub fn completion_fd(&self) -> BorrowedFd<'_> {
        self.peer.as_fd()
    }

    /// Receives one sealed byte image, then verifies frame integrity and the
    /// exact receipt a second time. No raw bytes are returned on any failure.
    pub fn collect(&mut self) -> Result<Vec<Vec<u8>>> {
        use crate::StoreError;
        let io = |error| StoreError::Io {
            operation: "collect remote member read",
            path: "(private service)".into(),
            source: error,
        };
        let (reply, mut fds) =
            receive::<RESPONSE>(self.peer.as_fd(), 1, RecvFlags::DONTWAIT).map_err(io)?;
        if reply != self.request[..RESPONSE] {
            return Err(io(invalid("foreign read result")));
        }
        // A terminal result must agree with the independent custody pipe.
        // Treat an early packet as a source loss rather than blocking FUSE.
        let flags = rustix::fs::fcntl_getfl(&self.custody).map_err(|error| io(error.into()))?;
        rustix::fs::fcntl_setfl(&self.custody, flags | OFlags::NONBLOCK)
            .map_err(|error| io(error.into()))?;
        let released = self.wait_terminal();
        rustix::fs::fcntl_setfl(&self.custody, flags).map_err(|error| io(error.into()))?;
        released.map_err(io)?;
        let data = File::from(fds.pop().unwrap());
        if !fcntl_get_seals(&data)
            .map_err(|err| io(err.into()))?
            .contains(SEALED)
            || data.metadata().map_err(io)?.len() != self.remaining
        {
            return Err(io(invalid("unsealed or incomplete read image")));
        }
        let mut start = 0_u64;
        let mut checked = Vec::with_capacity(self.plan.plans.len());
        let mut frame = Vec::new();
        for row in &self.plan.plans {
            let PreparedReadReceipt::Observed(receipt) = &row.receipt else {
                unreachable!("checked at submit")
            };
            let mut fetch = |record| -> Result<_> {
                let (_, len) = self.plan.lease.remote_frame(record)?;
                frame.resize(len as usize, 0);
                data.read_exact_at(&mut frame, start).map_err(io)?;
                start += len;
                self.plan.lease.verify_remote_frame(record, &frame)
            };
            let payload = fetch(&row.payload)?;
            verify_detached_payload(&payload, receipt)?;
            let copy = fetch(&row.copy)?;
            if PlacementReceipt::decode(&copy).as_ref() != Some(receipt) {
                return Err(StoreError::InvalidOptions {
                    reason: "remote read changed exact receipt copy",
                });
            }
            checked.push(payload);
        }
        Ok(checked)
    }

    /// Call outside dispatch. Keep the generation pin until the provider
    /// drops the admitted member even if the outcome socket closes early.
    pub fn wait_terminal(&mut self) -> io::Result<()> {
        loop {
            match self.custody.read(&mut [0]) {
                Ok(0) => return Ok(()),
                Ok(_) => return Err(invalid("unexpected custody signal bytes")),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

pub fn serve_reads(
    path: &Path,
    clients: usize,
    hold: impl Fn() -> io::Result<()> + Sync,
    before_reply_loss: impl Fn() -> io::Result<()> + Sync,
) -> io::Result<()> {
    serve_bounded(path, clients, |peer, slot| {
        let (request, mut fds) = receive::<REQUEST>(peer.as_fd(), 2, RecvFlags::empty())?;
        let custody = fds.pop().unwrap();
        let member = File::from(fds.pop().unwrap());
        let flags = rustix::fs::fcntl_getfl(&member)?;
        let size = member.metadata()?.len();
        if request[17..33] != member_id(&member)?
            || flags.intersection(OFlags::ACCMODE) != OFlags::RDONLY
        {
            return Err(invalid("read service rejected member identity or access"));
        }
        let count = usize::from(request[33]);
        if count == 0
            || count > MAX_SPANS
            || count % 2 != 0
            || request[0] > ReadProbe::HoldAfterReplyLoss as u8
        {
            return Err(invalid("invalid read service request"));
        }
        let mut spans = Vec::with_capacity(count);
        let mut total = 0;
        for pair in request[34..].chunks_exact(16).take(count) {
            let start = u64::from_le_bytes(pair[..8].try_into().unwrap());
            let len = u64::from_le_bytes(pair[8..].try_into().unwrap());
            if len == 0
                || start.checked_add(len).is_none_or(|end| end > size)
                || len > MAX_FRAME_BYTES - total
            {
                return Err(invalid("read exceeds member or byte grant"));
            }
            total += len;
            spans.push((start, len as usize));
        }
        if request[0] == ReadProbe::HoldAfterReplyLoss as u8 {
            before_reply_loss()?;
            rustix::net::shutdown(&peer, rustix::net::Shutdown::Write)?;
            // Return from the hold before the descriptor and custody token
            // leave this worker. Do not send a completion after EOF.
            return hold();
        }
        if request[0] == ReadProbe::Hold as u8 {
            hold()?;
        }
        let mut image = File::from(memfd_create(
            "tidefs-read-probe",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?);
        let mut frame = Vec::new();
        for (index, (start, len)) in spans.into_iter().enumerate() {
            frame.resize(len, 0);
            member.read_exact_at(&mut frame, start)?;
            if index == 0 && request[0] == ReadProbe::Damage as u8 {
                frame[0] ^= 1;
            }
            image.write_all(&frame)?;
        }
        fcntl_add_seals(&image, SEALED)?;
        drop(member);
        drop(custody);
        drop(slot);
        send(peer.as_fd(), &request[..RESPONSE], &[image.as_fd()])
    })
}
