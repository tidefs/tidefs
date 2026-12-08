// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded inline volume. Nothing is imported by trusting a digest alone.
use crate::{Decision, Domain};
use std::{collections::BTreeMap, io, num::NonZeroU64 as Nz};
use tidefs_canonical_frame::{
    encode_into, verify, volume_root, DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES,
    MAX_PAYLOAD,
};
use tidefs_delegation_rpc::{
    authority::{Reservations, WriteOutcome, WriteStatus},
    inline_io_range as range, Access, Holder, Scope, Use, INLINE_BLOCK_BYTES,
};
pub const VOLUME_BYTES: u64 = tidefs_delegation_rpc::INLINE_BYTES;
const MAGIC: &[u8; 8] = b"TWRT\x01\0\0\0";
fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}
// Keep the interpretation of existing v1 records unchanged on replay.
const BLOCK_MAGIC: &[u8; 8] = b"TWRT\x02\0\0\0";
fn tag(len: usize) -> &'static [u8; 8] {
    if len == INLINE_BLOCK_BYTES {
        BLOCK_MAGIC
    } else {
        MAGIC
    }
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
        if &b[..8] != tag(data.len()) || data.is_empty() || !d.io_range(at, data.len()) {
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
        if data.is_empty()
            || !(data.len() <= MAX_PAYLOAD
                || (data.len() == INLINE_BLOCK_BYTES
                    && at.is_multiple_of(INLINE_BLOCK_BYTES as u64)))
        {
            return Err(invalid());
        }
        let mut b = tag(data.len()).to_vec();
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
    pub fn empty_volume(pool: [u8; 16], dataset: [u8; 16]) -> Self {
        let root = volume_root(pool, DatasetId(dataset), VOLUME_BYTES, std::iter::empty());
        Self {
            pool,
            dataset,
            root,
            filesystem: false,
            volume_bytes: VOLUME_BYTES,
            peer_cache_slots: None,
        }
    }
    pub(super) fn inline_volume(&self) -> bool {
        self.volume_bytes == VOLUME_BYTES
            && self.root == Self::empty_volume(self.pool, self.dataset).root
    }
    pub(super) fn has_volume(&self) -> bool {
        self.volume_bytes != 0
    }
    pub(super) fn io_range(&self, at: u64, len: usize) -> bool {
        if self.inline_volume() {
            return range(at, len);
        }
        len == INLINE_BLOCK_BYTES
            && at.is_multiple_of(INLINE_BLOCK_BYTES as u64)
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
        if !self.contains_scope(s) || data.is_empty() || !self.io_range(at, data.len()) {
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
struct Chunk {
    reference: FrameRef,
    frame: Box<[u8; FRAME_BYTES]>,
}
#[derive(Default)]
pub(super) struct Volume {
    chunks: BTreeMap<u64, Chunk>,
    canonical: Option<Box<crate::canonical::Canonical>>,
    results: BTreeMap<Key, ([u8; 32], WriteOutcome)>,
}
impl Volume {
    pub(super) fn canonical(canonical: crate::canonical::Canonical) -> Self {
        Self {
            canonical: Some(Box::new(canonical)),
            ..Self::default()
        }
    }
    pub(super) fn after_apply(&self, index: u64) -> io::Result<()> {
        self.canonical
            .as_ref()
            .map_or(Ok(()), |c| c.after_apply(index))
    }
    pub(super) fn after_replay(&self) -> io::Result<()> {
        self.canonical.as_ref().map_or(Ok(()), |c| c.after_replay())
    }
    pub(super) fn root(&self, d: &Domain) -> [u8; 32] {
        if let Some(c) = &self.canonical {
            return c.root();
        }
        volume_root(
            d.pool,
            DatasetId(d.dataset),
            VOLUME_BYTES,
            self.chunks.values().map(|c| &c.reference),
        )
    }
    pub(super) fn read(&self, at: u64, n: usize) -> io::Result<Vec<u8>> {
        if let Some(c) = &self.canonical {
            return c.read(at, n);
        }
        if !range(at, n) {
            return Err(invalid());
        }
        let mut b = vec![0; n];
        let mut done = 0;
        while done < n {
            let pos = at as usize + done;
            let ord = (pos / MAX_PAYLOAD) as u64;
            let off = pos % MAX_PAYLOAD;
            let count = (MAX_PAYLOAD - off).min(n - done);
            if let Some(c) = self.chunks.get(&ord) {
                let bytes = verify(&c.reference, &*c.frame)
                    .map_err(|_| io::Error::other("invalid applied frame"))?;
                b[done..done + count].copy_from_slice(&bytes[off..off + count]);
            }
            done += count
        }
        Ok(b)
    }
    pub(super) fn witness(
        &self,
        q: tidefs_delegation_rpc::InlineRange,
    ) -> io::Result<(Vec<FrameRef>, Vec<u8>)> {
        if self.canonical.is_some() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut refs = Vec::with_capacity(self.chunks.len());
        let mut bytes = Vec::new();
        for (&ord, c) in &self.chunks {
            refs.push(c.reference);
            if q.covers(ord) {
                bytes.extend(c.frame.as_slice());
            }
        }
        Ok((refs, bytes))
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
        let root = self.root(d);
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
            } else if let Some(c) = &mut self.canonical {
                out.root = c.apply(index.get(), term, digest, e.before, e.at, e.data)?;
                out.count = e.data.len() as u32;
                out.status = WriteStatus::Written;
            } else {
                let mut changes = Vec::new();
                let mut done = 0;
                while done < e.data.len() {
                    let pos = e.at as usize + done;
                    let ord = pos / MAX_PAYLOAD;
                    let start = ord * MAX_PAYLOAD;
                    let within = pos - start;
                    let len = MAX_PAYLOAD.min(VOLUME_BYTES as usize - start);
                    let n = (len - within).min(e.data.len() - done);
                    let mut data = self.read(start as u64, len)?;
                    data[within..within + n].copy_from_slice(&e.data[done..done + n]);
                    let key = FrameKey {
                        kind: Kind::Data,
                        object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
                        dataset: DatasetId(d.dataset),
                        ordinal: ord as u64,
                        version: index.get(),
                    };
                    let mut frame = Box::new([0; FRAME_BYTES]);
                    let reference = encode_into(key, &data, &mut frame).map_err(|_| invalid())?;
                    changes.push((ord as u64, Chunk { reference, frame }));
                    done += n
                }
                self.chunks.extend(changes);
                out.status = WriteStatus::Written;
                out.count = e.data.len() as u32;
                out.root = self.root(d);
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
    fn committed_write_version_selects_one_shape_only() {
        let d = Domain::empty_volume([3; 16], [4; 16]);
        let s = Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [5; 16],
            incarnation: Nz::MIN,
        };
        for n in [MAX_PAYLOAD, INLINE_BLOCK_BYTES] {
            let mut raw =
                WriteRequest::from_peer(s, b"holder", Nz::MIN, Nz::MIN, d.root, 0, &vec![0x47; n])
                    .unwrap()
                    .payload;
            assert!(Entry::decode(&d, &raw).is_some());
            assert_eq!(raw[4], if n == MAX_PAYLOAD { 1 } else { 2 });
            raw[4] = 3 - raw[4];
            assert!(Entry::decode(&d, &raw).is_none());
        }
        let mut b = WriteRequest::from_peer(
            s,
            b"holder",
            Nz::MIN,
            Nz::MIN,
            d.root,
            0,
            &[0x47; INLINE_BLOCK_BYTES],
        )
        .unwrap()
        .payload;
        b[144] = 1;
        assert!(Entry::decode(&d, &b).is_none());
    }
}
