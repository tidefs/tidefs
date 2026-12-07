// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One durable, return-only slot per burned holder incarnation. Trusts the same
//! private, non-rollback state directory and exclusive identity as Holder::start.
use super::*;
use crate::RECORD_BYTES;
use ring::{hkdf, hmac};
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
    dir: PathBuf,
    key: hmac::Key,
    last: Mutex<Option<Recall>>,
}
impl Outbox {
    pub(super) fn new(dir: PathBuf, leaf: &CertificateDer<'_>, key: &PrivateKeyDer<'_>) -> Self {
        Self {
            dir,
            key: mac_key(leaf, key),
            last: Mutex::new(None),
        }
    }
    fn save(&self, r: &Recall) -> io::Result<()> {
        // Serialize only writers to this slot, never holder admission or recall.
        let mut last = self
            .last
            .lock()
            .map_err(|_| io::Error::other("return outbox poisoned"))?;
        if let Some(old) = last.as_ref() {
            if old != r
                && (r.grant < old.grant
                    || r.correlation <= old.correlation
                    || r.term < old.term
                    || r.config < old.config)
            {
                return Err(invalid());
            }
        }
        let record = r.return_record();
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        tmp.write_all(&record)?;
        tmp.write_all(hmac::sign(&self.key, &record).as_ref())?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.dir.join(name(r.scope, "returned")))?;
        // The rename may already be visible even if the directory sync fails.
        // Advance the in-process floor now; an equal retry performs a full save.
        *last = Some(r.clone());
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
}
impl ReturnPermit {
    /// Persist this exact locally drained round. Blocking IO; call outside
    /// admission locks. Success does not say that the quorum received anything.
    pub fn checkpoint(&self) -> io::Result<()> {
        self.outbox
            .as_ref()
            .ok_or(io::ErrorKind::PermissionDenied)?
            .save(&self.record)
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
        let marker = std::fs::symlink_metadata(state_dir.join(name(scope, "once")))?;
        if !marker.is_file() || marker.len() != 0 {
            return Err(invalid());
        }
        let path = state_dir.join(name(scope, "returned"));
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
        hmac::verify(&mac_key(&leaf, &key), &raw, &tag).map_err(|_| invalid())?;
        let record = Recall::from_record(&raw)?;
        if record.scope != scope {
            return Err(invalid());
        }
        Ok(Self {
            leaf,
            record,
            tls: tls_client(roots, chain, key, ALPN)?,
            outbox: None,
        })
    }
}
