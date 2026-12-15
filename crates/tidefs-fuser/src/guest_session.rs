//! Synchronous FUSE dispatch without a host mount or a guest memory handle.

use std::io;

use crate::request::{Request, RequestSender};
use crate::session::{DispatchState, SessionACL};
use crate::{CapturingSender, Filesystem};

/// One FUSE session for an independently authorized guest attachment.
/// The caller owns all translation between packed FUSE packets and the ring.
pub struct GuestSession<FS: Filesystem> {
    state: DispatchState<FS>,
    frame: Vec<u8>,
    max: usize,
    remount: bool,
}

impl<FS: Filesystem> GuestSession<FS> {
    /// The supervisor, not the guest, selects the one admitted persona.
    pub fn new(filesystem: FS, uid: u32, gid: u32, max_payload: u32) -> Self {
        let max_payload = max_payload.clamp(4096, 128 * 1024);
        Self {
            state: DispatchState::new(
                filesystem,
                SessionACL::All,
                uid,
                false,
                Some((uid, gid, max_payload)),
            ),
            frame: Vec::new(),
            max: max_payload as usize,
            remount: false,
        }
    }

    /// Allow a new INIT after a successful DESTROY. The carrier must have
    /// drained both queues, and the filesystem must support reinitialization.
    pub fn allow_remount(mut self) -> Self {
        self.remount = true;
        self
    }

    /// Run one checked request, returning the packed reply or an empty buffer
    /// for FORGET. No asynchronous reply ever retains a guest address.
    pub fn dispatch(
        &mut self,
        frame: &[u8],
        forget_lane: bool,
        capacity: usize,
    ) -> io::Result<Vec<u8>> {
        const HEADER: usize = 40;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid guest FUSE frame");
        if !(HEADER..=self.max + 4096).contains(&frame.len()) {
            return Err(bad());
        }
        let field = |bytes: &[u8]| {
            bytes
                .first_chunk()
                .copied()
                .map(u32::from_ne_bytes)
                .ok_or_else(bad)
        };
        use crate::ll::fuse_abi::fuse_opcode as Op;
        let code = field(&frame[4..])?;
        let forget = code == Op::FUSE_FORGET as u32 || code == Op::FUSE_BATCH_FORGET as u32;
        if field(frame)? as usize != frame.len()
            || forget != forget_lane
            || field(&frame[36..])? != 0
        {
            return Err(bad());
        }
        let init = code == Op::FUSE_INIT as u32;
        let reopening = self.state.destroy_result.is_some();
        if reopening {
            if !self.remount || !init || self.state.destroy_result != Some(Ok(())) {
                return Err(bad());
            }
        } else if self.state.initialized == init {
            return Err(bad());
        }
        self.frame.resize(frame.len() + 7, 0);
        let offset = self.frame.as_ptr().align_offset(8);
        let aligned = &mut self.frame[offset..offset + frame.len()];
        aligned.copy_from_slice(frame);
        let capture = CapturingSender::new();
        let request =
            Request::with_sender(RequestSender::Guest(capture.clone()), aligned).ok_or_else(bad)?;
        if reopening {
            self.state.restart_guest_mount();
        }
        request.dispatch(&mut self.state);
        if self.remount && matches!(self.state.destroy_result, Some(Err(_))) {
            return Err(io::Error::other("guest filesystem destroy failed"));
        }
        let reply = capture.take_data();
        if forget {
            return if reply.is_empty() {
                Ok(reply)
            } else {
                Err(bad())
            };
        }
        if reply.len() < 16
            || reply.len() > self.max + 4096
            || reply.len() > capacity
            || field(&reply)? as usize != reply.len()
            || reply[8..16] != frame[8..16]
        {
            return Err(bad());
        }
        Ok(reply)
    }
}
