// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Canonical block writes and immutable receipts for the committed log.
use crate::{Decision, Domain};
use std::{collections::BTreeMap, io, num::NonZeroU64 as Nz};
use tidefs_delegation_rpc::{
    authority::{Reservations, WriteOutcome, WriteStatus},
    Access, Holder, Scope, Use, VOLUME_BLOCK_BYTES,
};
// Retain the canonical block record bytes and digest across the cutover.
const BLOCK_MAGIC: &[u8; 8] = b"TWRT\x02\0\0\0";
fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}
#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
struct Key {
    owner: [u8; 16],
    inc: Nz,
    grant: Nz,
    op: Nz,
    leaf: [u8; 32],
}
pub(super) struct Entry<'a> {
    key: Key,
    before: [u8; 32],
    at: u64,
    data: &'a [u8],
}
impl<'a> Entry<'a> {
    pub(super) fn decode(d: &Domain, b: &'a [u8]) -> Option<Self> {
        if b.len() < 152 || b[8..24] != d.pool || b[24..40] != d.dataset {
            return None;
        }
        let num = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let at = num(144);
        let data = &b[152..];
        if &b[..8] != BLOCK_MAGIC || !d.io_range(at, data.len()) {
            return None;
        }
        Some(Self {
            key: Key {
                owner: b[40..56].try_into().ok()?,
                inc: Nz::new(num(56))?,
                grant: Nz::new(num(64))?,
                op: Nz::new(num(72))?,
                leaf: b[80..112].try_into().ok()?,
            },
            before: b[112..144].try_into().ok()?,
            at,
            data,
        })
    }
}
impl Entry<'_> {
    pub(super) fn scope(&self, d: &Domain) -> Scope {
        Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: self.key.owner,
            incarnation: self.key.inc,
        }
    }
    pub(super) fn fields(&self) -> (Nz, Nz, [u8; 32], u64, &[u8]) {
        (self.key.grant, self.key.op, self.before, self.at, self.data)
    }
}
/// Clone this immutable request to retry an unknown transport outcome. Raw
/// committed-log decoding is private, not an external client authentication API.
#[derive(Clone)]
pub struct WriteRequest {
    pub(super) payload: Vec<u8>,
}
impl WriteRequest {
    // The local gate or authenticated server provides the leaf, not the wire.
    pub(super) fn from_peer(
        s: Scope,
        leaf: &[u8],
        grant: Nz,
        op: Nz,
        before: [u8; 32],
        at: u64,
        data: &[u8],
    ) -> io::Result<Self> {
        if data.len() != VOLUME_BLOCK_BYTES || !at.is_multiple_of(VOLUME_BLOCK_BYTES as u64) {
            return Err(invalid());
        }
        let mut b = BLOCK_MAGIC.to_vec();
        b.extend(s.pool);
        b.extend(s.dataset);
        b.extend(s.holder);
        for n in [s.incarnation, grant, op] {
            b.extend(n.get().to_le_bytes())
        }
        b.extend(blake3::hash(leaf).as_bytes());
        b.extend(before);
        b.extend(at.to_le_bytes());
        b.extend(data);
        Ok(Self { payload: b })
    }
}
pub struct WriteReply {
    pub(super) digest: [u8; 32],
    pub(super) outcome: WriteOutcome,
}
impl WriteReply {
    pub fn outcome(&self) -> WriteOutcome {
        self.outcome
    }
}
#[must_use = "keep the pin until the exact committed outcome is known"]
pub struct PendingWrite<'a> {
    pin: Option<Use<'a>>,
    request: WriteRequest,
}
impl PendingWrite<'_> {
    pub fn request(&self) -> &WriteRequest {
        &self.request
    }
    /// A mismatched reply cannot release this pin. Leave the request available for retry.
    pub fn resolve(&mut self, reply: &WriteReply) -> io::Result<WriteOutcome> {
        if blake3::hash(&self.request.payload).as_bytes() != &reply.digest {
            return Err(invalid());
        }
        self.pin
            .take()
            .ok_or_else(invalid)?
            .complete()
            .map_err(|_| io::Error::other("holder gate"))?;
        Ok(reply.outcome)
    }
}
impl Domain {
    pub(super) fn io_range(&self, at: u64, len: usize) -> bool {
        self.canonical_volume()
            && len == VOLUME_BLOCK_BYTES
            && at.is_multiple_of(VOLUME_BLOCK_BYTES as u64)
            && at
                .checked_add(len as u64)
                .is_some_and(|end| end <= self.volume_bytes)
    }
    pub(super) fn contains_scope(&self, scope: Scope) -> bool {
        (scope.pool, scope.dataset) == (self.pool, self.dataset)
    }
    /// Trusted local-holder adapter. The grant's real holder supplies its credential;
    /// callers cannot provide a claimed peer identity. The socket ingress derives
    /// the same immutable log record from TLS and the logical wire operands.
    pub fn prepare_write<'a>(
        &self,
        h: &'a Holder,
        grant: Nz,
        op: Nz,
        before: [u8; 32],
        at: u64,
        data: &[u8],
    ) -> io::Result<PendingWrite<'a>> {
        let (s, leaf) = h.principal();
        if !self.contains_scope(s) || !self.io_range(at, data.len()) {
            return Err(invalid());
        }
        let pin = h
            .begin(grant, Access::Write)
            .map_err(|e| io::Error::other(format!("holder refused write: {e:?}")))?;
        let request = WriteRequest::from_peer(s, leaf, grant, op, before, at, data)?;
        Ok(PendingWrite {
            pin: Some(pin),
            request,
        })
    }
}
pub(super) struct Volume {
    canonical: Box<crate::canonical::Canonical>,
    results: BTreeMap<Key, ([u8; 32], WriteOutcome)>,
}

pub(super) enum PreparedRead {
    Detached(tidefs_pool_runtime::PreparedCommittedVolumeRead),
    Complete(Vec<u8>),
}
impl Volume {
    pub(super) fn canonical(canonical: crate::canonical::Canonical) -> Self {
        Self {
            canonical: Box::new(canonical),
            results: BTreeMap::new(),
        }
    }
    pub(super) fn after_apply(&self, index: u64) -> io::Result<()> {
        self.canonical.after_apply(index)
    }
    pub(super) fn after_replay(&self) -> io::Result<()> {
        self.canonical.after_replay()
    }
    pub(super) fn root(&self) -> [u8; 32] {
        self.canonical.root()
    }
    pub(super) fn read(&self, at: u64, n: usize) -> io::Result<Vec<u8>> {
        self.canonical.read(at, n)
    }
    pub(super) fn read_witness_range(&self, at: u64, count: usize) -> io::Result<Vec<u8>> {
        self.canonical.read_witness_range(at, count)
    }
    pub(super) fn prepare_read(&self, at: u64, n: usize) -> io::Result<PreparedRead> {
        self.canonical.prepare_read(at, n)
    }
    pub(super) fn receipt(
        &self,
        scope: Scope,
        grant: Nz,
        op: Nz,
        leaf: &[u8],
        digest: [u8; 32],
    ) -> Option<WriteReply> {
        let key = Key {
            owner: scope.holder,
            inc: scope.incarnation,
            grant,
            op,
            leaf: *blake3::hash(leaf).as_bytes(),
        };
        let (saved, outcome) = self.results.get(&key)?;
        (*saved == digest).then_some(WriteReply {
            digest,
            outcome: *outcome,
        })
    }
    /// Look up the immutable outcome under the actual peer key. Returning an
    /// exact decision is safe on any applied replica; an absence proves nothing.
    pub(super) fn ingress(
        &self,
        d: &Domain,
        t: &Reservations,
        req: &WriteRequest,
        leaf: &[u8],
    ) -> io::Result<Option<WriteReply>> {
        let e = Entry::decode(d, &req.payload).ok_or_else(invalid)?;
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        if &e.key.leaf != blake3::hash(leaf).as_bytes() {
            return Err(denied());
        }
        let digest = *blake3::hash(&req.payload).as_bytes();
        if let Some(saved) = self.receipt(e.scope(d), e.key.grant, e.key.op, leaf, digest) {
            return Ok(Some(saved));
        }
        if t.writer_leaf(e.scope(d), e.key.grant)
            .is_some_and(|l| l.as_ref() == leaf)
        {
            Ok(None)
        } else {
            Err(denied())
        }
    }
    /// Under the apply mutex. All validation/staging precedes changing the map.
    pub(super) fn apply(
        &mut self,
        d: &Domain,
        t: &Reservations,
        index: Nz,
        term: u64,
        raw: &[u8],
    ) -> io::Result<Decision> {
        let e = Entry::decode(d, raw).ok_or_else(invalid)?;
        let digest = *blake3::hash(raw).as_bytes();
        let root = self.root();
        let mut out = WriteOutcome {
            index,
            root,
            count: 0,
            status: WriteStatus::Closed,
        };
        if let Some((hash, old)) = self.results.get(&e.key) {
            if hash == &digest {
                return Ok(Decision::Write(*old));
            }
            out.status = WriteStatus::Conflict;
            return Ok(Decision::Write(out));
        }
        let scope = Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: e.key.owner,
            incarnation: e.key.inc,
        };
        if t.open_leaf(scope, e.key.grant, Access::Write)
            .is_some_and(|l| blake3::hash(l).as_bytes() == &e.key.leaf)
        {
            if e.before != root {
                out.status = WriteStatus::WrongRoot
            } else {
                out.root = self.canonical.apply(index.get(), term, digest, e.before, e.at, e.data)?;
                out.count = e.data.len() as u32;
                out.status = WriteStatus::Written;
            }
        }
        self.results.insert(e.key, (digest, out));
        Ok(Decision::Write(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn committed_volume_write_has_one_canonical_shape() {
        let d = crate::test_volume_domain();
        let s = Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [5; 16],
            incarnation: Nz::MIN,
        };
        let payload = [0x47; VOLUME_BLOCK_BYTES];
        let request = |at, bytes| {
            WriteRequest::from_peer(s, b"holder", Nz::MIN, Nz::MIN, d.root, at, bytes)
        };
        let mut raw = request(0, &payload).unwrap().payload;
        assert_eq!(&raw[..8], BLOCK_MAGIC);
        assert!(Entry::decode(&d, &raw).is_some());
        assert!(request(1, &payload).is_err());
        assert!(request(0, &payload[..4032]).is_err());
        raw[144] = 1;
        assert!(Entry::decode(&d, &raw).is_none());
        raw[144] = 0;
        raw[4] = 1;
        assert!(Entry::decode(&d, &raw).is_none());
        raw.truncate(152 + 4032);
        assert!(Entry::decode(&d, &raw).is_none());
    }
}
