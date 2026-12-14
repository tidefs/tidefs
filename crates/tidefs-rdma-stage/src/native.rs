// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    ffi::{c_int, c_void},
    ptr::{self, NonNull},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
// The C ABI always copies exactly 4096 bytes; fail compilation on a format change.
const _: () = assert!(FRAME_BYTES == 4096);
unsafe extern "C" {
    fn tds_open(out: *mut *mut c_void, retained: *mut c_int, gid: *const u8) -> c_int;
    fn tds_pair(s: *mut c_void, b: *mut c_void) -> c_int;
    fn tds_close(s: *mut c_void) -> c_int;
    fn tds_gid(s: *mut c_void, gid: *mut u8) -> c_int;
    fn tds_peer(
        s: *mut c_void, gid: *const u8, qpn: u32, rx_psn: u32, tx_psn: u32, retry_init: *mut c_int,
    ) -> c_int;
    fn tds_qpn(s: *mut c_void) -> u32;
    fn tds_post(s: *mut c_void, id: u64, src: *const u8) -> c_int;
    fn tds_flush(s: *mut c_void) -> c_int;
    fn tds_poll(s: *mut c_void, id: *mut u64, qp: *mut u32, op: *mut u32, len: *mut u32) -> c_int;
    fn tds_copy(s: *mut c_void, dst: *mut u8);
}
// Quarantine consumes budget until process exit. Device failure is not a way
// to allocate more registered memory or unpin a grant by reconnecting.
static ENDPOINTS: AtomicUsize = AtomicUsize::new(0);
pub(super) struct Native {
    raw: NonNull<c_void>,
    retained: bool,
    address: Option<peer::Route>,
}
impl Native {
    // None is reserved for refusal by our own counter, before entering verbs.
    fn try_open(gid: Option<&[u8; 16]>) -> io::Result<Option<Self>> {
        if ENDPOINTS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 16).then_some(n + 1)
            })
            .is_err()
        {
            return Ok(None);
        }
        let mut p = ptr::null_mut();
        let mut retained = 0;
        // SAFETY: two initialized writable outputs and either a readable
        // 16-byte GID or null for a local pair. C retains no Rust pointers.
        let e =
            unsafe { tds_open(&mut p, &mut retained, gid.map_or(ptr::null(), |g| g.as_ptr())) };
        if e != 0 {
            if retained == 0 {
                ENDPOINTS.fetch_sub(1, Ordering::Relaxed);
            }
            return Err(io::Error::from_raw_os_error(e));
        }
        Ok(Some(Self {
            raw: NonNull::new(p).expect("provider returned null stage"),
            retained: false,
            address: None,
        }))
    }
}
impl Lane<'_> {
    /// Two local endpoints on the first adapter, port 1, GID index 0. No TCP fallback.
    pub fn local_pair() -> io::Result<(Self, Self)> {
        let a = Native::try_open(None)?.ok_or(io::ErrorKind::WouldBlock)?;
        let b = Native::try_open(None)?.ok_or(io::ErrorKind::WouldBlock)?;
        for (s, t) in [(&a, &b), (&b, &a)] {
            // SAFETY: both allocated, distinct and idle; no WR can exist during setup.
            let e = unsafe { tds_pair(s.raw.as_ptr(), t.raw.as_ptr()) };
            if e != 0 {
                return Err(io::Error::from_raw_os_error(e));
            }
        }
        Ok((Self::new(Box::new(a)), Self::new(Box::new(b))))
    }
}
impl Port for Native {
    fn qp(&self) -> u32 {
        // SAFETY: allocation lives until drop.
        unsafe { tds_qpn(self.raw.as_ptr()) }
    }
    fn post(&mut self, id: u64, src: Option<&[u8; FRAME_BYTES]>) -> io::Result<()> {
        // SAFETY: exclusive lane with one idle staging slot. Source is copied synchronously.
        let e = unsafe {
            tds_post(
                self.raw.as_ptr(),
                id,
                src.map_or(ptr::null(), |b| b.as_ptr()),
            )
        };
        if e != 0 {
            Err(io::Error::from_raw_os_error(e))
        } else {
            Ok(())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: this lane exclusively owns its live, single-WR QP.
        let e = unsafe { tds_flush(self.raw.as_ptr()) };
        if e != 0 {
            Err(io::Error::from_raw_os_error(e))
        } else {
            Ok(())
        }
    }
    fn poll(&mut self) -> io::Result<Option<Completion>> {
        let (mut id, mut qp, mut op, mut len) = (0, 0, 0, 0); // SAFETY: live CQ and distinct writable scalar outputs.
        match unsafe { tds_poll(self.raw.as_ptr(), &mut id, &mut qp, &mut op, &mut len) } {
            0 => Ok(None),
            1 => Ok(Some(Completion {
                id,
                qp,
                kind: match op {
                    1 => CompletionKind::Success(Op::Send),
                    2 => CompletionKind::Success(Op::Recv),
                    3 => CompletionKind::Flushed,
                    _ => CompletionKind::Invalid,
                },
                len,
            })),
            _ => Err(io::Error::other("provider CQ failure")),
        }
    }
    fn copy(&self, out: &mut [u8; FRAME_BYTES]) {
        // SAFETY: private caller validated a successful full receive; no repost yet.
        unsafe { tds_copy(self.raw.as_ptr(), out.as_mut_ptr()) }
    }
    fn quarantine(&mut self) {
        self.retained = true
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        // SAFETY: Lane quarantines pending work before field destruction. C preserves dependencies on cleanup failure.
        if !self.retained && unsafe { tds_close(self.raw.as_ptr()) } == 0 {
            ENDPOINTS.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Native {
    pub(super) fn try_for_peer(expected_gid: &[u8; 16]) -> io::Result<Option<Self>> {
        Self::try_open_peer(Some(expected_gid))
    }

    #[cfg(test)]
    pub(super) fn try_default_peer() -> io::Result<Option<Self>> {
        Self::try_open_peer(None)
    }

    fn try_open_peer(gid: Option<&[u8; 16]>) -> io::Result<Option<Self>> {
        use ring::rand::{SecureRandom, SystemRandom};
        let Some(mut raw) = Self::try_open(gid)? else {
            return Ok(None);
        };
        let mut gid = [0u8; 16];
        // SAFETY: live idle endpoint and exactly sixteen writable bytes.
        let e = unsafe { tds_gid(raw.raw.as_ptr(), gid.as_mut_ptr()) };
        if e != 0 {
            return Err(io::Error::from_raw_os_error(e));
        }
        let mut random = [0; 4];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| io::Error::other("PSN entropy"))?;
        raw.address = Some(peer::Route {
            gid,
            qpn: raw.qp(),
            psn: u32::from_le_bytes(random) & 0xffffff,
        });
        Ok(Some(raw))
    }
}
impl peer::Idle for Native {
    fn route(&self) -> peer::Route {
        self.address.expect("native peer endpoint")
    }
    fn connect(&mut self, r: peer::Route, deadline: Instant) -> io::Result<()> {
        let l = self.route();
        let attempt = |retry_init| {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // SAFETY: exclusively owned idle endpoint, a 16-byte GID, and
            // either a writable stage flag or null to disable the query.
            let e = unsafe {
                tds_peer(self.raw.as_ptr(), r.gid.as_ptr(), r.qpn, r.psn, l.psn, retry_init)
            };
            if e != 0 {
                return Err(io::Error::from_raw_os_error(e));
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            Ok(())
        };
        let mut still_init = 0;
        let result = attempt(&mut still_init);
        // Keep the checked transcript and endpoint; there are no posted WRs.
        let pause = Duration::from_millis(50);
        if still_init != 0 && deadline.saturating_duration_since(Instant::now()) > pause {
            std::thread::sleep(pause);
            return attempt(ptr::null_mut());
        }
        result
    }
}
