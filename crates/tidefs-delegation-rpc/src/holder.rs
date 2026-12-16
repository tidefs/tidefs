// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{tls_client, Recall, Until, ALPN};
#[cfg(target_os = "linux")]
mod fuse_arm;
#[cfg(target_os = "linux")]
pub use fuse_arm::{FuseWriterArm, StoppedFuseWaiter, StoppedFuseWriter};
#[cfg(target_os = "linux")]
mod ublk_arm;
#[cfg(target_os = "linux")]
pub use ublk_arm::{StoppedUblkWriter, UblkRecovery, UblkWriterArm};
mod outbox;
use outbox::Outbox;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::net::TcpStream;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Scope {
    pub pool: [u8; 16],
    pub dataset: [u8; 16],
    pub holder: [u8; 16],
    pub incarnation: NonZeroU64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Access {
    Read,
    Write,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BoundView {
    pub applied_index: NonZeroU64,
    pub root_digest: [u8; 32],
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GrantOffer {
    pub scope: Scope,
    pub serial: NonZeroU64,
    pub mode: Access,
    pub view: BoundView,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateError {
    ForeignScope,
    Retired,
    Occupied,
    NoGrant,
    ReadOnly,
    AtCapacity,
    InvalidRange,
    Poisoned,
}

#[derive(Default)]
struct Gate {
    stopped: u64,
    active: Option<GrantOffer>,
    pins: usize,
    watched_serial: Option<NonZeroU64>,
    writer_used: bool,
}
impl Gate {
    fn settle(&mut self) {
        if self.pins == 0 && self.active.is_some_and(|o| o.serial.get() <= self.stopped) {
            self.active = None;
        }
    }
}

/// One mediated dataset in one cache-domain incarnation. Never clone the key
/// and state directory into another running kernel/VM. No same-incarnation
/// restart: once started, even a clean exit burns this scoped incarnation.
pub struct Holder {
    pub(crate) leaf: CertificateDer<'static>,
    scope: Scope,
    gate: Mutex<Gate>,
    outbox: Arc<Outbox>,
    tls: Arc<ClientConfig>,
}
impl Holder {
    /// `state_dir` must already be durable, private and shared by *every*
    /// activation of this scope on the host. A pre-existing marker, even empty,
    /// refuses admission. It is not a lockfile to delete after process death.
    pub fn start(
        state_dir: &Path,
        scope: Scope,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let leaf = chain
            .first()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
            .clone();
        let dir = state_dir.canonicalize()?;
        let outbox = Arc::new(Outbox::new(dir.clone(), &leaf, &key));
        let tls = tls_client(roots, chain, key, ALPN)?;
        let parent = File::open(&dir)?;
        let marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(outbox::name(scope, "once")))?;
        marker.sync_all()?;
        parent.sync_all()?;
        Ok(Self {
            scope,
            gate: Mutex::default(),
            outbox,
            leaf,
            tls,
        })
    }
    /// Enrollment identity only; not evidence of an active grant.
    pub fn principal(&self) -> (Scope, &CertificateDer<'static>) {
        (self.scope, &self.leaf)
    }
    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }
    fn lock(&self) -> Result<MutexGuard<'_, Gate>, GateError> {
        self.gate.lock().map_err(|_| GateError::Poisoned)
    }

    /// Has this holder permanently closed admission for `serial`? An idle
    /// attachment may use `true` to start teardown. `false` is not a grant,
    /// and neither result proves that outstanding uses have drained.
    pub fn is_retired(&self, serial: NonZeroU64) -> Result<bool, GateError> {
        Ok(serial.get() <= self.lock()?.stopped)
    }

    /// One bounded, nonblocking publication from an attachment that still
    /// owns its lifetime pin. Never wait for I/O or reenter the holder here.
    /// A locally completed I/O is not independently publishable after recall.
    pub fn publish_attachment<T>(
        &self,
        offer: GrantOffer,
        publish: impl FnOnce() -> T,
    ) -> Result<T, GateError> {
        let gate = self.lock()?;
        if gate.active != Some(offer) || gate.pins == 0 || offer.serial.get() <= gate.stopped {
            return Err(GateError::Retired);
        }
        Ok(publish())
    }

    /// Apply an authenticated, committed offer from the pool control path.
    pub fn offer(&self, offer: GrantOffer) -> Result<(), GateError> {
        if offer.scope != self.scope {
            return Err(GateError::ForeignScope);
        }
        let mut g = self.lock()?;
        if offer.serial.get() <= g.stopped {
            return Err(GateError::Retired);
        }
        match g.active {
            Some(o) if o == offer => Ok(()),
            Some(_) => Err(GateError::Occupied),
            None => {
                g.writer_used = false;
                g.active = Some(offer);
                Ok(())
            }
        }
    }
    /// One recall observer for the exact installed grant. This is not an IO pin:
    /// the observer must not prevent the work it watches from draining.
    pub fn watch(&self, offer: GrantOffer) -> Result<GrantWatch<'_>, GateError> {
        let mut gate = self.lock()?;
        if gate.active != Some(offer) {
            return Err(GateError::NoGrant);
        }
        if gate.watched_serial == Some(offer.serial) {
            return Err(GateError::Occupied);
        }
        // A worker still awaiting an older release ACK does not own this grant.
        gate.watched_serial = Some(offer.serial);
        Ok(GrantWatch {
            holder: self,
            offer,
        })
    }
    /// Reserve an unused writer incarnation/serial for one block attachment.
    /// A replayed offer must not reset its operation counter or captured root.
    pub fn attach_writer(&self, o: GrantOffer) -> Result<Use<'_>, GateError> {
        let mut g = self.lock()?;
        if g.active != Some(o) || o.mode != Access::Write {
            return Err(GateError::NoGrant);
        }
        if o.serial.get() <= g.stopped {
            return Err(GateError::Retired);
        }
        if g.writer_used || g.pins != 0 {
            return Err(GateError::Occupied);
        }
        g.writer_used = true;
        g.pins = 1;
        Ok(Use {
            holder: self,
            serial: o.serial,
            read_view: None,
        })
    }
    /// Pin the exact grant for a new use. Timeouts/cancellation do not complete
    /// the work; losing a token intentionally leaves a pin requiring fencing.
    pub fn begin(&self, serial: NonZeroU64, mode: Access) -> Result<Use<'_>, GateError> {
        self.begin_checked(serial, |o| {
            if o.mode == Access::Read && mode == Access::Write {
                Err(GateError::ReadOnly)
            } else {
                Ok(())
            }
        })
        .map(|(pin, ())| pin)
    }
    /// A cache, immutable frame or reader device requires a frozen view. A
    /// writer can serve committed reads, but cannot supply this view. Reject
    /// it before recording any use against its one fresh attachment.
    pub fn begin_read_view(&self, serial: NonZeroU64) -> Result<(Use<'_>, BoundView), GateError> {
        self.begin_checked(serial, |o| match o.mode {
            Access::Read => Ok(o.view),
            Access::Write => Err(GateError::NoGrant),
        })
    }
    fn begin_checked<T>(
        &self,
        serial: NonZeroU64,
        check: impl FnOnce(GrantOffer) -> Result<T, GateError>,
    ) -> Result<(Use<'_>, T), GateError> {
        let mut g = self.lock()?;
        let o = g
            .active
            .filter(|o| o.serial == serial)
            .ok_or(GateError::NoGrant)?;
        if serial.get() <= g.stopped {
            return Err(GateError::Retired);
        }
        let selected = check(o)?;
        if g.pins == 128 || (o.mode == Access::Write && g.pins != 0) {
            return Err(GateError::AtCapacity);
        }
        if o.mode == Access::Write {
            g.writer_used = true;
        }
        g.pins += 1;
        Ok((
            Use {
                holder: self,
                serial,
                read_view: (o.mode == Access::Read).then_some(o.view),
            },
            selected,
        ))
    }
    /// Apply an authenticated recall; retry after drain if it returns None.
    /// No waiting for workers or socket I/O while holding the admission lock.
    pub fn recall(&self, r: &Recall) -> Result<Option<ReturnPermit>, GateError> {
        if r.scope != self.scope {
            return Err(GateError::ForeignScope);
        }
        let mut g = self.lock()?;
        g.stopped = g.stopped.max(r.grant.get());
        g.settle();
        if g.active.is_some_and(|o| o.serial <= r.grant) {
            return Ok(None);
        }
        Ok(Some(ReturnPermit {
            record: r.clone(),
            custody: ReturnCustody::Live(self.outbox.clone()),
            leaf: self.leaf.clone(),
            tls: self.tls.clone(),
        }))
    }
}

/// Exclusive observation only. Dropping this token does not alter the active
/// grant, retirement floor, or outstanding use count.
pub struct GrantWatch<'a> {
    holder: &'a Holder,
    offer: GrantOffer,
}
impl GrantWatch<'_> {
    pub fn offer(&self) -> GrantOffer {
        self.offer
    }
    pub fn holder(&self) -> &Holder {
        self.holder
    }
}
impl Drop for GrantWatch<'_> {
    fn drop(&mut self) {
        if let Ok(mut g) = self.holder.lock() {
            if g.watched_serial == Some(self.offer.serial) {
                g.watched_serial = None;
            }
        }
    }
}

/// One linear token per admitted operation. Do not complete until the adapter
/// can no longer expose a result from this use or issue associated device I/O.
#[must_use = "a lost use token leaves its grant pinned"]
pub struct Use<'a> {
    holder: &'a Holder,
    serial: NonZeroU64,
    read_view: Option<BoundView>,
}
impl Use<'_> {
    /// Only read-only grants freeze the view across operations. A writer must
    /// instead resolve its latest committed state and any outstanding mutation.
    pub fn read_view(&self) -> Option<BoundView> {
        self.read_view
    }
    /// Serialize bounded read publication or a nonblocking queue submission
    /// with recall. No network exchange, completion wait, or holder reentry
    /// under this lock.
    pub fn publish_read<T>(&self, publish: impl FnOnce() -> T) -> Result<T, GateError> {
        let g = self.holder.lock()?;
        if self.serial.get() <= g.stopped
            || !g.active.is_some_and(|o| {
                o.mode == Access::Read && o.serial == self.serial && Some(o.view) == self.read_view
            })
        {
            return Err(GateError::Retired);
        }
        Ok(publish())
    }
    /// Identity of the actual local gate, not a user-supplied holder ID.
    pub fn principal(&self) -> (Scope, &CertificateDer<'static>) {
        self.holder.principal()
    }
    pub fn serial(&self) -> NonZeroU64 {
        self.serial
    }

    /// Deliver authenticated filesystem metadata or bytes only on the exact
    /// still-open writer. The callback must not reenter or perform network I/O.
    pub fn publish_writer_observation<T>(&self, publish: impl FnOnce() -> T) -> Result<T, GateError> {
        let gate = self.holder.lock()?;
        if self.serial.get() <= gate.stopped || !gate.active.is_some_and(|o| o.mode == Access::Write && o.serial == self.serial) {
            return Err(GateError::Retired);
        }
        Ok(publish())
    }
    /// Copy an authority-read result only while this grant still admits it.
    /// Writers serialize all local uses; unknown writes keep that gate pinned.
    pub fn publish_committed(
        &self,
        root: [u8; 32],
        src: &[u8],
        dst: &mut [u8],
    ) -> Result<(), GateError> {
        if src.len() != dst.len()
            || (!src.is_empty() && src.len() != crate::VOLUME_BLOCK_BYTES)
        {
            return Err(GateError::InvalidRange);
        }
        let g = self.holder.lock()?;
        if g.stopped >= self.serial.get()
            || !g.active.is_some_and(|o| {
                o.serial == self.serial && (o.mode == Access::Write || o.view.root_digest == root)
            })
        {
            return Err(GateError::Retired);
        }
        dst.copy_from_slice(src);
        Ok(())
    }
    /// Retire the shared serial and release only this attachment's pin. All
    /// other pins must still drain. Call only after the device and its consumers
    /// are quiescent.
    pub fn retire_and_complete(self) -> Result<(), GateError> {
        let mut g = self.holder.lock()?;
        g.stopped = g.stopped.max(self.serial.get());
        g.pins -= 1;
        g.settle();
        Ok(())
    }
    pub fn complete(self) -> Result<(), GateError> {
        let mut g = self.holder.lock()?;
        g.pins -= 1;
        g.settle();
        Ok(())
    }
}

/// Constructible only after closing the gate and draining the grant. May be
/// replayed on a fresh connection after an unknown delivery outcome.
#[derive(Clone)]
pub struct ReturnPermit {
    custody: ReturnCustody,
    leaf: CertificateDer<'static>,
    record: Recall,
    tls: Arc<ClientConfig>,
}
#[derive(Clone)]
enum ReturnCustody {
    Live(Arc<Outbox>),
    Saved(Arc<Outbox>),
}
impl ReturnPermit {
    /// Immutable identity of a return that already passed the local drain gate.
    pub fn binding(&self) -> (&Recall, &CertificateDer<'static>) {
        (&self.record, &self.leaf)
    }
    /// Routes (DNS identity and leaf pin) come from the trusted authority view.
    /// Success means written to the stream, not received or quorum committed.
    pub fn send(
        &self,
        socket: TcpStream,
        server: ServerName<'static>,
        authority_leaf: &CertificateDer<'_>,
        deadline: Instant,
    ) -> io::Result<()> {
        let mut tls = ClientConnection::new(self.tls.clone(), server).map_err(io::Error::other)?;
        let mut io = Until { socket, deadline };
        while tls.is_handshaking() {
            tls.complete_io(&mut io)?;
        }
        if tls.alpn_protocol() != Some(ALPN)
            || tls.peer_certificates().and_then(|c| c.first()) != Some(authority_leaf)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "wrong return protocol or authority certificate",
            ));
        }
        let mut stream = StreamOwned::new(tls, io);
        stream.write_all(&self.record.return_record())?;
        stream.conn.send_close_notify();
        stream.flush()
    }
}
