// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::io::{Seek, SeekFrom};

const SUFFIX: &str = "linux-ublk-unused-writer";

fn binding(scope: Scope, roster: [u8; 32]) -> Vec<u8> {
    let mut bytes = outbox::name(scope, SUFFIX).into_bytes();
    bytes.extend(roster);
    bytes
}

/// Held by the managed Linux ublk launcher, never by a guest or kernel owner.
#[must_use]
pub struct UblkWriterArm<'a> {
    _holder: &'a Holder,
    file: File,
}

impl Holder {
    pub fn arm_ublk_writer(&self, roster: [u8; 32]) -> io::Result<UblkWriterArm<'_>> {
        let file = self.outbox.arm(self.scope, SUFFIX, &binding(self.scope, roster))?;
        Ok(UblkWriterArm { _holder: self, file })
    }
}

impl UblkWriterArm<'_> {
    /// Call before handing the offer to any code that can admit the device.
    /// Any visible suffix disqualifies recovery, even if admission never ran.
    pub fn spend(&mut self) -> io::Result<()> {
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(&[1])?;
        self.file.sync_all()
    }
}

/// Holds exclusive custody of an original activation that never admitted
/// a managed ublk device. Does not open a Holder or authorize any device I/O.
pub struct UnusedUblkWriter {
    _lock: File,
    outbox: Arc<Outbox>,
    scope: Scope,
    roster: [u8; 32],
    grant: NonZeroU64,
    leaf: CertificateDer<'static>,
    tls: Arc<ClientConfig>,
}

impl UnusedUblkWriter {
    pub fn recover(
        state_dir: &Path,
        scope: Scope,
        roster: [u8; 32],
        grant: NonZeroU64,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let leaf = chain.first().ok_or(io::ErrorKind::InvalidInput)?.clone();
        let outbox = Arc::new(Outbox::new(state_dir.canonicalize()?, &leaf, &key));
        let lock = outbox.open_arm(scope, SUFFIX)?;
        Outbox::lock_arm(&lock, "Linux ublk")?;
        outbox.verify_arm(&lock, &binding(scope, roster)).map_err(|error| {
            io::Error::new(error.kind(), format!("no valid unused ublk writer record: {error}"))
        })?;
        let tls = tls_client(roots, chain, key, ALPN)?;
        Ok(Self { _lock: lock, outbox, scope, roster, grant, leaf, tls })
    }

    pub fn binding(&self) -> (Scope, [u8; 32], NonZeroU64, &CertificateDer<'static>) {
        (self.scope, self.roster, self.grant, &self.leaf)
    }

    fn permit(&self, record: Recall) -> io::Result<ReturnPermit> {
        if record.scope != self.scope || record.grant != self.grant {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(ReturnPermit {
            record,
            custody: ReturnCustody::Saved(self.outbox.clone()),
            leaf: self.leaf.clone(),
            tls: self.tls.clone(),
        })
    }

    pub fn saved_return(&self) -> io::Result<Option<ReturnPermit>> {
        match self.outbox.load(self.scope) {
            Ok(record) => self.permit(record).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Checkpoint only the authenticated recall of the exact committed grant.
    pub fn checkpoint_recall(&self, recall: Recall) -> io::Result<ReturnPermit> {
        let permit = self.permit(recall)?;
        self.outbox.save(&permit.record, false)?;
        Ok(permit)
    }
}
