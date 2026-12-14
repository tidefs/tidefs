// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use host::{Lane, Pending, Status, Ticket};
use std::os::fd::BorrowedFd;

pub fn parse_id(value: &str) -> std::result::Result<[u8; 16], String> {
    if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("compact ID requires 32 hexadecimal digits".into());
    }
    let mut bytes = [0; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * i..2 * i + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(bytes)
}

pub fn serve_lane(
    directory: &Path,
    locks: &Path,
    lane: Lane,
    workers: usize,
    cap: usize,
    gates: &[(Identity, u64, &Path)],
    writeback: Option<fn(&std::fs::File, u64, u64)>,
    protected: Option<host::ProtectedWrite>,
) -> io::Result<()> {
    host::serve_compact_lane(directory, locks, lane, workers, cap, gates, writeback, protected)
}

pub struct Reader {
    pub(super) member: Member,
    pub(super) live: State,
    pub(super) serial: u64,
    pub(super) writer: Option<super::mount_write::Writer>,
}

impl Reader {
    pub fn open(
        path: &Path,
        locks: &Path,
        id: Identity,
        dataset: DatasetId,
        key: &[u8; 32],
    ) -> Result<Self> {
        let member = open_claim(path, locks, id, false)?;
        match member.recover(key) {
            Ok((_, live, _)) if member.dataset == dataset => Ok(Self {
                member,
                live,
                serial: 0,
                writer: None,
            }),
            failure => {
                member.finish()?;
                Err(failure
                    .err()
                    .unwrap_or_else(|| refusal("compact dataset differs from requested ID")))
            }
        }
    }

    /// The mount holds its immutable selected view and one completion slot
    /// for each outstanding request. No read can select or modify a birth.
    pub fn submit(&mut self, sockets: &Path, mapping: usize) -> io::Result<MountedRead> {
        let loc = self
            .live
            .mappings
            .get(mapping)
            .ok_or_else(|| io::Error::other("unknown compact mapping"))?;
        self.serial = self
            .serial
            .checked_add(1)
            .ok_or_else(|| io::Error::other("compact read serial exhausted"))?;
        let custody = self
            .member
            .guard(FlockOperation::NonBlockingLockShared)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let body = host::buffer(None)?;
        let member = host::read_only(&self.member.file)?;
        let ticket = Ticket {
            identity: self.member.identity,
            serial: self.serial,
            birth: (loc.epoch, loc.sequence),
            grain: loc.grain,
            digest: loc.digest,
        };
        let pending = host::submit(sockets, Lane::Read, ticket, &member, &custody, &body)?;
        Ok(MountedRead {
            pending,
            body,
            digest: loc.digest,
            _custody: custody,
        })
    }

    pub fn finish(self) -> Result<()> {
        // Close startup registration before a clean teardown releases
        // import authority. Member::finish still checks delegated custody.
        drop(self.writer);
        self.member.finish()
    }
}

pub struct MountedRead {
    pending: Pending,
    body: File,
    digest: [u8; 32],
    _custody: File,
}

pub enum ReadResult {
    Bytes(Box<[u8]>),
    Busy,
    Failed,
}

impl MountedRead {
    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.pending.readiness()
    }

    pub fn poll(&self) -> io::Result<Option<ReadResult>> {
        Ok(match self.pending.poll()? {
            None => None,
            Some(Status::Done) => Some(ReadResult::Bytes(host::read_result(
                &self.body,
                &self.digest,
            )?)),
            Some(Status::Busy) => Some(ReadResult::Busy),
            Some(Status::Failed(_)) => Some(ReadResult::Failed),
        })
    }
}
