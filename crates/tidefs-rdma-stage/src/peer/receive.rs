// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! After a definite receive post, control failure or a caller deadline is not
//! completion. Hand the discard-only observer back to the local owner.
use super::*;

#[must_use = "a failed read may still own a receive that needs draining"]
pub struct ReceiveError<'a> {
    cause: io::Error,
    drain: Option<Box<ReceiveDrain<'a>>>,
}
impl<'a> ReceiveError<'a> {
    /// None means there is no resumable observer. It does NOT prove quiescence:
    /// an ambiguous provider failure may already have quarantined the endpoint.
    pub fn into_parts(self) -> (io::Error, Option<ReceiveDrain<'a>>) {
        (self.cause, self.drain.map(|d| *d))
    }
}
impl From<io::Error> for ReceiveError<'_> {
    fn from(cause: io::Error) -> Self {
        Self { cause, drain: None }
    }
}
impl std::fmt::Debug for ReceiveError<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReceiveError")
            .field("cause", &self.cause)
            .field("discard_pending", &self.drain.is_some())
            .finish()
    }
}
impl<'a> PeerFlight<'a> {
    fn abandon_receive(self, cause: io::Error) -> ReceiveError<'a> {
        match self.discard_receive() {
            Ok(drain) => ReceiveError {
                cause,
                drain: Some(Box::new(drain)),
            },
            Err(e) => fail(e).into(),
        }
    }
    pub(super) fn announce_receive(
        self,
        ready: impl FnOnce() -> io::Result<()>,
    ) -> Result<Self, ReceiveError<'a>> {
        match ready() {
            Ok(()) => Ok(self),
            Err(cause) => Err(self.abandon_receive(cause)),
        }
    }
    /// Finish this posted receive, or return its discard-only observer when
    /// the deadline expires. A timeout neither copies bytes nor issues a retry.
    pub fn finish_receive_until(
        self,
        dst: &mut [u8],
        end: Instant,
    ) -> Result<(), ReceiveError<'a>> {
        self.finish_into(Some(dst), end)
    }
    pub(super) fn finish_into(
        mut self,
        mut dst: Option<&mut [u8]>,
        end: Instant,
    ) -> Result<(), ReceiveError<'a>> {
        if self.lane.flight.as_ref().map(|f| f.op) != Some(Op::Recv) {
            return Err(invalid().into());
        }
        loop {
            if Instant::now() >= end {
                return Err(self.abandon_receive(io::ErrorKind::TimedOut.into()));
            }
            match self.poll_into(dst.as_deref_mut()).map_err(fail)? {
                Progress::Published => return Ok(()),
                Progress::Pending => std::thread::yield_now(),
                Progress::Sent => return Err(invalid().into()),
            }
        }
    }
}
impl ReceiveDrain<'_> {
    /// A time budget bounds this wait, not the lifetime of the operation.
    /// The caller can resume polling the same discard after TimedOut.
    pub fn wait_until(&mut self, end: Instant) -> io::Result<DiscardedReceive> {
        while Instant::now() < end {
            if let Some(done) = self.poll().map_err(fail)? {
                return Ok(done);
            }
            std::thread::yield_now();
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}
