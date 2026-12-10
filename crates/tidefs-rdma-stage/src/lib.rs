// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One local immutable-frame transfer at a time per dedicated QP and CQ. The
//! local pair is reusable. A remote queue is bound to an authenticated,
//! single-use frame exchange and never exported as a reusable lane.
#![cfg(any(feature = "verbs", test))]
#[cfg(feature = "verbs")]
mod native;
pub mod peer;
use std::{io, num::NonZeroU64};
use tidefs_canonical_frame::{verify, FRAME_BYTES};
use tidefs_delegation_rpc::{CacheReadError, FrameUse, Holder};
use tidefs_local_member::VolumeProjection;
#[derive(Debug)]
pub enum Error {
    Busy,
    Quarantined,
    UnexpectedCompletion,
    Provider(io::Error),
    Read(CacheReadError),
}
impl From<CacheReadError> for Error {
    fn from(e: CacheReadError) -> Self {
        Self::Read(e)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Op {
    Send,
    Recv,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompletionKind {
    Success(Op),
    Flushed,
    Invalid,
}
struct Completion {
    id: u64,
    qp: u32,
    kind: CompletionKind,
    len: u32,
}
// Private provider boundary: never hand an application pointer to a device.
// A post failure can be ambiguous. A recv copy is permitted only after match.
trait Port {
    fn qp(&self) -> u32;
    fn post(&mut self, id: u64, src: Option<&[u8; FRAME_BYTES]>) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn poll(&mut self) -> io::Result<Option<Completion>>;
    fn copy(&self, out: &mut [u8; FRAME_BYTES]);
    fn quarantine(&mut self);
}
struct Flight<'a> {
    id: u64,
    op: Op,
    frame: FrameUse<'a>,
}
pub struct Lane<'a> {
    port: Box<dyn Port>,
    next: u64,
    flight: Option<Flight<'a>>,
    quarantined: bool,
}
#[derive(Debug, Eq, PartialEq)]
pub enum Progress {
    Pending,
    Sent,
    Published,
}
enum Completed<T> {
    Pending,
    Sent,
    Received(T),
}
impl From<Completed<()>> for Progress {
    fn from(outcome: Completed<()>) -> Self {
        match outcome {
            Completed::Pending => Self::Pending,
            Completed::Sent => Self::Sent,
            Completed::Received(()) => Self::Published,
        }
    }
}
impl<'a> Lane<'a> {
    fn new(port: Box<dyn Port>) -> Self {
        Self {
            port,
            next: 1,
            flight: None,
            quarantined: false,
        }
    }
    fn ready(&self) -> Result<(), Error> {
        if self.quarantined || self.next == u64::MAX {
            Err(Error::Quarantined)
        } else if self.flight.is_some() {
            Err(Error::Busy)
        } else {
            Ok(())
        }
    }
    fn post(&mut self, frame: FrameUse<'a>, src: Option<&[u8; FRAME_BYTES]>) -> Result<(), Error> {
        let id = self.next;
        self.next += 1;
        self.flight = Some(Flight {
            id,
            op: if src.is_some() { Op::Send } else { Op::Recv },
            frame,
        });
        let flight = self.flight.as_ref().unwrap();
        match flight.frame.submit_if_open(|| self.port.post(id, src)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                self.quarantine();
                Err(Error::Provider(e))
            }
            Err(e) => {
                self.flight.take().unwrap().frame.finish()?;
                Err(Error::Read(e))
            }
        }
    }
    pub fn recv(
        &mut self,
        h: &'a Holder,
        serial: NonZeroU64,
        map: &VolumeProjection<'_>,
        ordinal: u64,
    ) -> Result<(), Error> {
        self.ready()?;
        self.post(FrameUse::begin(h, serial, map, ordinal)?, None)
    }
    pub fn send(
        &mut self,
        h: &'a Holder,
        serial: NonZeroU64,
        map: &VolumeProjection<'_>,
        ordinal: u64,
        bytes: &[u8; FRAME_BYTES],
    ) -> Result<(), Error> {
        self.ready()?;
        let f = FrameUse::begin(h, serial, map, ordinal)?;
        if verify(&f.expected(), bytes).is_err() {
            f.finish()?;
            return Err(Error::Read(CacheReadError::InvalidFrame));
        }
        self.post(f, Some(bytes))
    }
    fn quarantine(&mut self) {
        self.quarantined = true;
        self.port.quarantine()
    }
    /// Nonblocking. Empty polls and caller timeouts neither consume nor recycle
    /// anything. Any ambiguous error permanently closes this lane and retains the
    /// pending pin and provider resources. Receive bytes remain private until gate
    /// publication. A send completion is not acceptance at the other endpoint.
    pub fn poll(&mut self, dst: &mut [u8]) -> Result<Progress, Error> {
        self.poll_with(|_| Ok(()), |frame, bytes| frame.publish(bytes, dst)).map(Into::into)
    }
    fn poll_with<T>(
        &mut self,
        open: impl FnOnce(&mut [u8; FRAME_BYTES]) -> io::Result<()>,
        publish: impl FnOnce(FrameUse<'a>, &[u8]) -> Result<T, CacheReadError>,
    ) -> Result<Completed<T>, Error> {
        if self.quarantined {
            return Err(Error::Quarantined);
        }
        let f = self.flight.as_ref().ok_or(Error::UnexpectedCompletion)?;
        let c = match self.port.poll() {
            Ok(None) => return Ok(Completed::Pending),
            Ok(Some(c)) => c,
            Err(e) => {
                self.quarantine();
                return Err(Error::Provider(e));
            }
        };
        if c.qp != self.port.qp()
            || c.id != f.id
            || c.kind != CompletionKind::Success(f.op)
            || (f.op == Op::Recv && c.len as usize > FRAME_BYTES)
        {
            self.quarantine();
            return Err(Error::UnexpectedCompletion);
        }
        let f = self.flight.take().unwrap();
        match f.op {
            Op::Send => {
                f.frame.finish()?;
                Ok(Completed::Sent)
            }
            Op::Recv if c.len as usize == FRAME_BYTES => {
                let mut b = [0; FRAME_BYTES];
                self.port.copy(&mut b);
                if let Err(e) = open(&mut b) {
                    f.frame.finish()?;
                    return Err(Error::Provider(e));
                }
                Ok(Completed::Received(publish(f.frame, &b)?))
            }
            Op::Recv => {
                f.frame.finish()?;
                Err(Error::Read(CacheReadError::InvalidFrame))
            }
        }
    }
}
impl Drop for Lane<'_> {
    fn drop(&mut self) {
        if self.flight.is_some() {
            self.port.quarantine()
        }
    }
}
#[cfg(test)]
mod tests;
