// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

const SUFFIX: &str = "linux-ublk-unused-writer";
const BOOT_BYTES: usize = 36;
const USE_BYTES: usize = 8 + BOOT_BYTES;

/// Which local proof makes it safe to return the stopped writer's grant.
pub enum UblkRecovery<'a> {
    /// No device admission was possible.
    Unused,
    /// Admission was possible, but the original kernel and its consumers ended.
    Rebooted(&'a [u8; BOOT_BYTES]),
}

fn binding(scope: Scope, roster: [u8; 32]) -> Vec<u8> {
    let mut bytes = outbox::name(scope, SUFFIX).into_bytes();
    bytes.extend(roster);
    bytes
}

/// Held by the managed Linux ublk launcher, never by a guest or kernel owner.
#[must_use]
pub struct UblkWriterArm<'a> {
    holder: &'a Holder,
    roster: [u8; 32],
    file: File,
}

impl Holder {
    pub fn arm_ublk_writer(&self, roster: [u8; 32]) -> io::Result<UblkWriterArm<'_>> {
        let file = self.outbox.arm(self.scope, SUFFIX, &binding(self.scope, roster))?;
        Ok(UblkWriterArm { holder: self, roster, file })
    }
}

impl UblkWriterArm<'_> {
    /// Call before handing the offer to any code that can admit the device.
    /// Any visible suffix disqualifies unused recovery; only an exact, complete
    /// authenticated suffix on a later boot can support reboot recovery.
    pub fn spend(&mut self, serial: NonZeroU64, boot: &[u8; BOOT_BYTES]) -> io::Result<()> {
        let mut used = [0; USE_BYTES];
        used[..8].copy_from_slice(&serial.get().to_le_bytes());
        used[8..].copy_from_slice(boot);
        self.holder.outbox.append_arm(&self.file, &binding(self.holder.scope, self.roster), &used)
    }
}

/// Holds exclusive custody after an unused launch or termination of the
/// originating kernel. Does not open a Holder or authorize any device I/O.
pub struct StoppedUblkWriter {
    _lock: File,
    outbox: Arc<Outbox>,
    scope: Scope,
    roster: [u8; 32],
    grant: NonZeroU64,
    leaf: CertificateDer<'static>,
    tls: Arc<ClientConfig>,
}

impl StoppedUblkWriter {
    pub fn recover(
        state_dir: &Path,
        scope: Scope,
        roster: [u8; 32],
        grant: NonZeroU64,
        recovery: UblkRecovery<'_>,
        roots: RootCertStore,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        // Both the arm and the saved return remain authenticated by the
        // sealed original leaf even if the RPC client presents a reissue.
        let outbox = Arc::new(Outbox::new(state_dir.canonicalize()?, &leaf, &key));
        let lock = outbox.open_arm(scope, SUFFIX)?;
        Outbox::lock_arm(&lock, "Linux ublk")?;
        let exact = binding(scope, roster);
        match recovery {
            UblkRecovery::Unused => outbox.verify_arm(&lock, &exact).map_err(|error| {
                io::Error::new(error.kind(), format!("no valid unused ublk writer record: {error}"))
            })?,
            UblkRecovery::Rebooted(current) => {
                let mut used = [0; USE_BYTES];
                outbox.verify_arm_suffix(&lock, &exact, &mut used).map_err(|error| {
                    io::Error::new(error.kind(), format!("no valid admitted ublk writer record: {error}"))
                })?;
                if used[..8] != grant.get().to_le_bytes() {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "admitted ublk record binds a different grant"));
                }
                if used[8..] == current[..] {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "admitted ublk writer belongs to the current Linux boot"));
                }
            }
        }
        let tls = tls_client(roots, vec![leaf.clone()], key, ALPN)?;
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
