// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{Recall, Until, ALPN};
use rustls::client::Resumption;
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
    Poisoned,
}

#[derive(Default)]
struct Gate {
    stopped: u64,
    active: Option<GrantOffer>,
    pins: usize,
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
    scope: Scope,
    gate: Mutex<Gate>,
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
        let mut tls =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map_err(io::Error::other)?
                .with_root_certificates(roots)
                .with_client_auth_cert(chain, key)
                .map_err(io::Error::other)?;
        tls.resumption = Resumption::disabled();
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let parent = File::open(state_dir)?;
        let name = format!(
            "delegation-{:032x}-{:032x}-{:032x}-{:016x}.once",
            u128::from_be_bytes(scope.pool),
            u128::from_be_bytes(scope.dataset),
            u128::from_be_bytes(scope.holder),
            scope.incarnation
        );
        let marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(state_dir.join(name))?;
        marker.sync_all()?;
        parent.sync_all()?;
        Ok(Self {
            scope,
            gate: Mutex::default(),
            tls: Arc::new(tls),
        })
    }
    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }
    fn lock(&self) -> Result<MutexGuard<'_, Gate>, GateError> {
        self.gate.lock().map_err(|_| GateError::Poisoned)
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
                g.active = Some(offer);
                Ok(())
            }
        }
    }
    /// Pin the exact grant for a new use. Timeouts/cancellation do not complete
    /// the work; losing a token intentionally leaves a pin requiring fencing.
    pub fn begin(&self, serial: NonZeroU64, mode: Access) -> Result<Use<'_>, GateError> {
        let mut g = self.lock()?;
        let o = g
            .active
            .filter(|o| o.serial == serial)
            .ok_or(GateError::NoGrant)?;
        if serial.get() <= g.stopped {
            return Err(GateError::Retired);
        }
        if o.mode == Access::Read && mode == Access::Write {
            return Err(GateError::ReadOnly);
        }
        if g.pins == 128 {
            return Err(GateError::AtCapacity);
        }
        g.pins += 1;
        Ok(Use {
            holder: self,
            serial,
            read_view: (o.mode == Access::Read).then_some(o.view),
        })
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
            tls: self.tls.clone(),
        }))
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
    // Keep the final bounded memory copy and cache installation atomic with
    // admission closure. Internal callers must not perform I/O or wait here.
    pub(crate) fn publish_read(&self, publish: impl FnOnce()) -> Result<(), GateError> {
        let g = self.holder.lock()?;
        if self.serial.get() <= g.stopped
            || !g.active.is_some_and(|o| {
                o.mode == Access::Read && o.serial == self.serial && Some(o.view) == self.read_view
            })
        {
            return Err(GateError::Retired);
        }
        publish();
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
pub struct ReturnPermit {
    record: Recall,
    tls: Arc<ClientConfig>,
}
impl ReturnPermit {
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
