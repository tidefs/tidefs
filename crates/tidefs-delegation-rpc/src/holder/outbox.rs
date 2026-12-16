// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One durable, return-only slot per burned holder incarnation. Trusts the same
//! private, non-rollback state directory and exclusive identity as Holder::start.
use super::*;
use crate::RECORD_BYTES;
use ring::{hkdf, hmac};
use rustix::fs::{flock, FlockOperation};
use std::{io::Read, path::PathBuf};
const CONTEXT: &[u8] = b"TideFS/local/drained-return/v1";
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
pub(super) fn name(s: Scope, suffix: &str) -> String {
    format!(
        "delegation-{:032x}-{:032x}-{:032x}-{:016x}.{suffix}",
        u128::from_be_bytes(s.pool),
        u128::from_be_bytes(s.dataset),
        u128::from_be_bytes(s.holder),
        s.incarnation
    )
}
fn mac_key(leaf: &CertificateDer<'_>, key: &PrivateKeyDer<'_>) -> hmac::Key {
    // Bind to the exact enrolled leaf and secret key encoding. No private key
    // bytes are written to the file or taken from the recovery record.
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, CONTEXT).extract(key.secret_der());
    let info = [leaf.as_ref()];
    prk.expand(&info, hmac::HMAC_SHA256)
        .expect("fixed length")
        .into()
}
pub(super) struct Outbox {
    pub(super) dir: PathBuf,
    pub(super) key: hmac::Key,
}
impl Outbox {
    pub(super) fn new(dir: PathBuf, leaf: &CertificateDer<'_>, key: &PrivateKeyDer<'_>) -> Self {
        Self {
            dir,
            key: mac_key(leaf, key),
        }
    }
    pub(super) fn marker(&self, scope: Scope) -> io::Result<File> {
        let path = self.dir.join(name(scope, "once"));
        let meta = std::fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.len() != 0 {
            return Err(invalid());
        }
        File::open(path)
    }
    #[cfg(target_os = "linux")]
    pub(super) fn arm(&self, scope: Scope, suffix: &str, bytes: &[u8]) -> io::Result<File> {
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        flock(file.as_file(), FlockOperation::NonBlockingLockExclusive)?;
        file.write_all(bytes)?;
        file.write_all(hmac::sign(&self.key, bytes).as_ref())?;
        file.as_file().sync_all()?;
        let file = file.persist_noclobber(self.dir.join(name(scope, suffix)))?;
        File::open(&self.dir)?.sync_all()?;
        Ok(file)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn open_arm(&self, scope: Scope, suffix: &str) -> io::Result<File> {
        use rustix::fs::{open, Mode, OFlags};
        self.marker(scope)?;
        Ok(File::from(open(
            self.dir.join(name(scope, suffix)),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn lock_arm(file: &File, carrier: &str) -> io::Result<()> {
        flock(file, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
            let error = io::Error::from(error);
            io::Error::new(error.kind(), format!("{carrier} writer recovery needs exclusive custody: {error}"))
        })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn append_arm(&self, mut file: &File, binding: &[u8], suffix: &[u8]) -> io::Result<()> {
        use std::io::{Seek, SeekFrom};
        let mut signed = binding.to_vec();
        signed.extend(suffix);
        file.seek(SeekFrom::End(0))?;
        file.write_all(suffix)?;
        file.write_all(hmac::sign(&self.key, &signed).as_ref())?;
        file.sync_all()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn verify_arm(&self, file: &File, expected: &[u8]) -> io::Result<()> {
        self.verify_arm_suffix(file, expected, &mut [])
    }

    #[cfg(target_os = "linux")]
    pub(super) fn verify_arm_suffix(&self, mut file: &File, expected: &[u8], suffix: &mut [u8]) -> io::Result<()> {
        let meta = file.metadata()?;
        let suffix_len = if suffix.is_empty() { 0 } else { suffix.len() + 32 };
        if !meta.is_file() || meta.len() != (expected.len() + 32 + suffix_len) as u64 {
            return Err(invalid());
        }
        let mut record = vec![0; expected.len()];
        let mut tag = [0; 32];
        file.read_exact(&mut record)?;
        file.read_exact(&mut tag)?;
        if record != expected {
            return Err(invalid());
        }
        hmac::verify(&self.key, &record, &tag).map_err(|_| invalid())?;
        if !suffix.is_empty() {
            file.read_exact(suffix)?;
            file.read_exact(&mut tag)?;
            record.extend_from_slice(suffix);
            hmac::verify(&self.key, &record, &tag).map_err(|_| invalid())?;
        }
        if file.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn load(&self, scope: Scope) -> io::Result<Recall> {
        let path = self.dir.join(name(scope, "returned"));
        let meta = std::fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.len() != (RECORD_BYTES + 32) as u64 {
            return Err(invalid());
        }
        let mut file = File::open(path)?;
        let mut raw = [0; RECORD_BYTES];
        let mut tag = [0; 32];
        file.read_exact(&mut raw)?;
        file.read_exact(&mut tag)?;
        if file.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        hmac::verify(&self.key, &raw, &tag).map_err(|_| invalid())?;
        let r = Recall::from_record(&raw)?;
        if r.scope != scope {
            return Err(invalid());
        }
        Ok(r)
    }
    pub(super) fn save(&self, r: &Recall, recovering: bool) -> io::Result<()> {
        // The permanent marker serializes writers in live and recovery
        // processes. Only this slot is locked, never the holder gate.
        let marker = self.marker(r.scope)?;
        flock(&marker, FlockOperation::LockExclusive)?;
        match self.load(r.scope) {
            Ok(old) if &old == r => (),
            Ok(old) if newer_round(&old, r) &&
                (if recovering { r.grant == old.grant } else { r.grant >= old.grant }) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !recovering => (),
            Err(e) => return Err(e),
            _ => return Err(invalid()),
        }
        let record = r.return_record();
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        tmp.write_all(&record)?;
        tmp.write_all(hmac::sign(&self.key, &record).as_ref())?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.dir.join(name(r.scope, "returned")))?;
        // A visible rename is the floor even if the directory sync fails.
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
}
fn newer_round(old: &Recall, r: &Recall) -> bool {
    r.scope == old.scope && r.correlation > old.correlation && r.term >= old.term && r.config >= old.config
}
impl ReturnPermit {
    /// Persist this exact locally drained round. Blocking IO; call outside
    /// admission locks. Success does not say that the quorum received anything.
    pub fn checkpoint(&self) -> io::Result<()> {
        let ReturnCustody::Live(outbox) = &self.custody else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        outbox.save(&self.record, false)
    }
    /// Carry a saved drain to a newer recall of the same grant, obtained
    /// from the authenticated authority. Persist it before attempting return.
    pub fn renew_checkpoint(&self, record: Recall) -> io::Result<Self> {
        let ReturnCustody::Saved(outbox) = &self.custody else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        if record.grant != self.record.grant || !newer_round(&self.record, &record) {
            return Err(invalid());
        }
        outbox.save(&record, true)?;
        Ok(Self { record, ..self.clone() })
    }
    /// Recover the last checkpoint for the *expected* scope and grant. This
    /// never activates a Holder, discovers a grant, or refreshes the recall.
    pub fn recover(
        state_dir: &Path,
        scope: Scope,
        grant: NonZeroU64,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let saved = Self::recover_checkpoint(state_dir, scope, roots, chain, key)?;
        if saved.record.grant != grant {
            return Err(invalid());
        }
        Ok(saved)
    }
    /// Load only the authenticated return in this known scope's single slot.
    /// Its grant may be older than a current reservation: check binding() and
    /// attribute any receipt only to that return. Never opens an admission gate.
    pub fn recover_checkpoint(
        state_dir: &Path,
        scope: Scope,
        roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        let leaf = chain.first().ok_or(io::ErrorKind::InvalidInput)?.clone();
        let outbox = Outbox::new(state_dir.canonicalize()?, &leaf, &key);
        outbox.marker(scope)?;
        let record = outbox.load(scope)?;
        Ok(Self {
            leaf,
            record,
            tls: tls_client(roots, chain, key, ALPN)?,
            custody: ReturnCustody::Saved(Arc::new(outbox)),
        })
    }
}
