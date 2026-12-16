// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use ring::hmac;
use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};
use std::io::Read;

const SUFFIX: &str = "linux-fuse-writer";

fn binding(scope: Scope, seed: [u8; 32], grant: NonZeroU64) -> Vec<u8> {
    // The full scoped name separates this record from other authenticated
    // outbox records and binds every field of the burned incarnation.
    let mut bytes = outbox::name(scope, SUFFIX).into_bytes();
    bytes.extend(seed);
    bytes.extend(grant.get().to_le_bytes());
    bytes
}

/// Must cover the entire lifetime of the uncached, single-process Linux FUSE
/// carrier. Do not copy its device channel or use this for a kernel/guest owner.
#[must_use]
pub struct FuseWriterArm<'a> {
    _holder: &'a Holder,
    _file: File,
}

impl Holder {
    /// Before attaching FUSE, durably bind its exact writer grant on the
    /// original node. Publish the inode only after taking its exclusive lock.
    pub fn arm_fuse_writer(&self, offer: GrantOffer, seed: [u8; 32]) -> io::Result<FuseWriterArm<'_>> {
        if seed == [0; 32]
            || offer.mode != Access::Write
            || self.lock().map_err(|_| io::ErrorKind::PermissionDenied)?.active != Some(offer)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let bytes = binding(self.scope, seed, offer.serial);
        let mut file = tempfile::NamedTempFile::new_in(&self.outbox.dir)?;
        flock(file.as_file(), FlockOperation::NonBlockingLockExclusive)?;
        file.write_all(&bytes)?;
        file.write_all(hmac::sign(&self.outbox.key, &bytes).as_ref())?;
        file.as_file().sync_all()?;
        let file = file.persist_noclobber(self.outbox.dir.join(outbox::name(self.scope, SUFFIX)))?;
        File::open(&self.outbox.dir)?.sync_all()?;
        Ok(FuseWriterArm { _holder: self, _file: file })
    }
}

/// Exclusive recovery custody of an armed Linux FUSE writer. Never opens a
/// holder gate, admits I/O, or proves that a filesystem pathname detached.
pub struct StoppedFuseWriter {
    _lock: File,
    outbox: Arc<Outbox>,
    scope: Scope,
    seed: [u8; 32],
    grant: NonZeroU64,
    leaf: CertificateDer<'static>,
    tls: Arc<ClientConfig>,
}

impl StoppedFuseWriter {
    /// Requires the original private, non-rollback holder directory and key.
    /// A copied directory or a second node running the same incarnation is
    /// outside this recovery boundary, just as for Holder::start.
    pub fn recover(
        state_dir: &Path,
        scope: Scope,
        seed: [u8; 32],
        grant: NonZeroU64,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let leaf = chain.first().ok_or(io::ErrorKind::InvalidInput)?.clone();
        let outbox = Arc::new(Outbox::new(state_dir.canonicalize()?, &leaf, &key));
        outbox.marker(scope)?;
        let mut file = File::from(open(
            outbox.dir.join(outbox::name(scope, SUFFIX)),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?);
        let expected = binding(scope, seed, grant);
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid Linux FUSE writer binding");
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() != (expected.len() + 32) as u64 {
            return Err(invalid());
        }
        flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|e| {
            io::Error::new(io::Error::from(e).kind(), format!("Linux FUSE writer recovery needs exclusive custody: {e}"))
        })?;
        let mut record = vec![0; expected.len()];
        let mut tag = [0; 32];
        file.read_exact(&mut record)?;
        file.read_exact(&mut tag)?;
        if record != expected || file.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        hmac::verify(&outbox.key, &record, &tag).map_err(|_| invalid())?;
        let tls = tls_client(roots, chain, key, ALPN)?;
        Ok(Self { _lock: file, outbox, scope, seed, grant, leaf, tls })
    }

    pub fn binding(&self) -> (Scope, [u8; 32], NonZeroU64, &CertificateDer<'static>) {
        (self.scope, self.seed, self.grant, &self.leaf)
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

    /// A checkpoint from a prior attempt is preferable to a fresh recall;
    /// the row may be gone but the exact release receipt still exists.
    pub fn saved_return(&self) -> io::Result<Option<ReturnPermit>> {
        match self.outbox.load(self.scope) {
            Ok(record) => self.permit(record).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Accept only the fresh authenticated quorum recall for this binding.
    /// At its committed position the old grant stops authorizing any edit.
    pub fn checkpoint_recall(&self, recall: Recall) -> io::Result<ReturnPermit> {
        let permit = self.permit(recall)?;
        self.outbox.save(&permit.record, false)?;
        Ok(permit)
    }
}
