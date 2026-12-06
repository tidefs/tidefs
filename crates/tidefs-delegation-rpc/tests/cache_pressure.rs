// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rcgen::{CertificateParams, KeyPair};
use rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore};
use std::{num::NonZeroU64 as Nz, path::Path};
use tidefs_canonical_frame::{
    encode_into, volume_root, DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES,
    MAX_PAYLOAD,
};
use tidefs_delegation_rpc::{
    Access, BoundView, CacheReadError, GrantOffer, Holder, InlineFill, InlineLookup, Scope,
    VolumeCache, INLINE_BYTES,
};
const POOL: [u8; 16] = [3; 16];
const DS: DatasetId = DatasetId([4; 16]);
fn scope(id: u8) -> Scope {
    Scope {
        pool: POOL,
        dataset: DS.0,
        holder: [id; 16],
        incarnation: Nz::MIN,
    }
}
fn holder(dir: &Path, scope: Scope, applied: u64, refs: &[FrameRef]) -> Holder {
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let h = Holder::start(
        dir,
        scope,
        RootCertStore::empty(),
        vec![cert.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )
    .unwrap();
    h.offer(GrantOffer {
        scope,
        serial: Nz::MIN,
        mode: Access::Read,
        view: BoundView {
            applied_index: Nz::new(applied).unwrap(),
            root_digest: volume_root(
                scope.pool,
                DatasetId(scope.dataset),
                INLINE_BYTES,
                refs.iter(),
            ),
        },
    })
    .unwrap();
    h
}
fn frame(ordinal: u64, version: u64, byte: u8) -> (FrameRef, [u8; FRAME_BYTES]) {
    let mut b = [0; FRAME_BYTES];
    let r = encode_into(
        FrameKey {
            dataset: DS,
            object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
            kind: Kind::Data,
            ordinal,
            version,
        },
        &[byte; MAX_PAYLOAD],
        &mut b,
    )
    .unwrap();
    (r, b)
}
fn miss<'a>(cache: &'a VolumeCache, h: &'a Holder, offset: u64, len: usize) -> InlineFill<'a> {
    let InlineLookup::Miss(m) = cache.inline(h, Nz::MIN, offset, len).unwrap() else {
        panic!("unexpected resident answer")
    };
    m
}
#[test]
fn other_verified_view_at_same_ordinal_cannot_substitute_after_eviction() {
    let dir = tempfile::tempdir().unwrap();
    let (ra, ba) = frame(1, 3, 0xaa);
    let (rb, bb) = frame(1, 3, 0xbb);
    assert_eq!(ra.key, rb.key);
    assert_ne!(ra.digest, rb.digest);
    let a = holder(dir.path(), scope(1), 8, &[ra]);
    let b = holder(dir.path(), scope(2), 8, &[rb]);
    let cache = VolumeCache::default();
    cache.set_frame_limit(1).unwrap();
    for limit in [0, 33, usize::MAX] {
        assert!(matches!(
            cache.set_frame_limit(limit),
            Err(CacheReadError::Range)
        ));
    }
    let off = MAX_PAYLOAD as u64;
    let warm = |h: &Holder, r, frame: &[u8]| {
        miss(&cache, h, off, 1)
            .stage(vec![r], frame)
            .unwrap()
            .publish(&mut [0])
            .unwrap()
    };
    assert!(matches!(
        miss(&cache, &a, 0, 4096).assemble(),
        Err(CacheReadError::WrongView)
    ));
    miss(&cache, &a, 0, 0)
        .stage(vec![ra], &[])
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let mut read = miss(&cache, &a, 0, 4096).assemble().unwrap();
    assert_eq!(read.next_frame().unwrap(), Some(ra));
    assert!(matches!(
        miss(&cache, &a, 0, 4096).assemble().unwrap().finish(),
        Err(CacheReadError::NotCached)
    ));
    warm(&a, ra, &ba);
    warm(&b, rb, &bb);
    assert!(matches!(read.capture(), Err(CacheReadError::NotCached)));
    assert_eq!(read.next_frame().unwrap(), Some(ra));
    warm(&a, ra, &ba);
    assert_eq!(read.next_frame().unwrap(), None);
    // Evict the selected payload and replace the map again. Only the typed private
    // read, still pinned to A, can now return the sparse prefix and A's tail.
    warm(&b, rb, &bb);
    let mut dst = [0x55; 4096];
    read.finish().unwrap().publish(&mut dst).unwrap();
    assert_eq!(&dst[..MAX_PAYLOAD], &[0; MAX_PAYLOAD]);
    assert_eq!(&dst[MAX_PAYLOAD..], &[0xaa; 4096 - MAX_PAYLOAD]);
    assert!(matches!(
        cache.inline(&a, Nz::MIN, off, 1).unwrap(),
        InlineLookup::Miss(_)
    ));
}

#[test]
fn cache_only_completion_requires_verified_bytes_and_its_own_open_grant() {
    use tidefs_delegation_rpc::{FrameUse, GateError, Recall};
    let dir = tempfile::tempdir().unwrap();
    let (r, bytes) = frame(0, 3, 0x31);
    let a = holder(dir.path(), scope(1), 8, &[r]);
    let b = holder(dir.path(), scope(2), 8, &[r]);
    let cache = VolumeCache::default();
    miss(&cache, &a, 0, 0)
        .stage(vec![r], &[])
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let bind = || FrameUse::begin_inline(&a, Nz::MIN, &cache, 0).unwrap();
    let mut corrupt = bytes;
    corrupt[FRAME_BYTES - 1] ^= 1;
    assert!(matches!(
        bind().install(&corrupt),
        Err(CacheReadError::InvalidFrame)
    ));
    // An explicitly empty output is not the absence of an output. A length
    // mismatch must abort installation as well as the copy.
    assert!(matches!(
        bind().publish(&bytes, &mut []),
        Err(CacheReadError::Range)
    ));
    assert_eq!(miss(&cache, &b, 0, 1).missing_frames().unwrap(), [r]);
    let late = bind();
    let recall = Recall {
        scope: scope(1),
        grant: Nz::MIN,
        correlation: Nz::MIN,
        term: Nz::MIN,
        config: Nz::MIN,
    };
    assert!(a.recall(&recall).unwrap().is_none());
    assert!(matches!(
        late.install(&bytes),
        Err(CacheReadError::Gate(GateError::Retired))
    ));
    assert!(a.recall(&recall).unwrap().is_some());
    assert_eq!(miss(&cache, &b, 0, 1).missing_frames().unwrap(), [r]);
    FrameUse::begin_inline(&b, Nz::MIN, &cache, 0)
        .unwrap()
        .install(&bytes)
        .unwrap();
    let InlineLookup::Hit(read) = cache.inline(&b, Nz::MIN, 0, MAX_PAYLOAD).unwrap() else {
        panic!("completed fill missing")
    };
    let mut out = [0x55; MAX_PAYLOAD];
    read.publish(&mut out).unwrap();
    assert_eq!(out, [0x31; MAX_PAYLOAD]);
}

#[test]
fn a_missing_frame_does_not_hide_recall() {
    let dir = tempfile::tempdir().unwrap();
    let (r, _) = frame(0, 3, 0x31);
    let h = holder(dir.path(), scope(1), 8, &[r]);
    let cache = VolumeCache::default();
    miss(&cache, &h, 0, 0)
        .stage(vec![r], &[])
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let mut read = miss(&cache, &h, 0, 4096).assemble().unwrap();
    assert_eq!(read.next_frame().unwrap(), Some(r));
    let recall = tidefs_delegation_rpc::Recall {
        scope: scope(1),
        grant: Nz::MIN,
        correlation: Nz::MIN,
        term: Nz::MIN,
        config: Nz::MIN,
    };
    assert!(matches!(read.capture(), Err(CacheReadError::NotCached)));
    assert!(h.recall(&recall).unwrap().is_none());
    assert!(matches!(
        read.capture(),
        Err(CacheReadError::Gate(
            tidefs_delegation_rpc::GateError::Retired
        ))
    ));
    drop(read);
    assert!(h.recall(&recall).unwrap().is_some());
}

#[test]
fn selecting_a_missing_head_preserves_a_newly_resident_tail() {
    let dir = tempfile::tempdir().unwrap();
    let (head, a) = frame(0, 3, 0x31);
    let (tail, b) = frame(1, 3, 0x72);
    let refs = [head, tail];
    let h = holder(dir.path(), scope(1), 8, &refs);
    let cache = VolumeCache::default();
    cache.set_frame_limit(1).unwrap();
    miss(&cache, &h, 0, 0)
        .stage(refs.to_vec(), &[])
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let mut read = miss(&cache, &h, 0, 4096).assemble().unwrap();
    // Tail arrives after assembly. The head fetch then evicts that tail.
    let warm = |at, bytes: &[u8]| {
        miss(&cache, &h, at, 1)
            .stage(refs.to_vec(), bytes)
            .unwrap()
            .publish(&mut [0])
            .unwrap()
    };
    warm(MAX_PAYLOAD as u64, &b);
    assert_eq!(read.next_frame().unwrap(), Some(head));
    warm(0, &a);
    assert!(matches!(
        cache.inline(&h, Nz::MIN, MAX_PAYLOAD as u64, 1).unwrap(),
        InlineLookup::Miss(_)
    ));
    read.capture().unwrap();
    assert_eq!(read.next_frame().unwrap(), None);
    let mut dst = [0x55; 4096];
    read.finish().unwrap().publish(&mut dst).unwrap();
    assert_eq!(&dst[..MAX_PAYLOAD], &[0x31; MAX_PAYLOAD]);
    assert_eq!(&dst[MAX_PAYLOAD..], &[0x72; 4096 - MAX_PAYLOAD]);
}

#[test]
fn reused_map_must_fit_the_whole_pinned_view() {
    let dir = tempfile::tempdir().unwrap();
    // The highest version is not the final row, nor the row we read.
    let (newest, _) = frame(0, 7, 0x71);
    let (older, bytes) = frame(1, 2, 0x21);
    let rows = [newest, older];
    let installed = holder(dir.path(), scope(1), 8, &rows);
    let boundary = holder(dir.path(), scope(2), 7, &rows);
    // Deliberately inconsistent local offer: don't assume a healthy quorum
    // ever issues this combination of root and index.
    let early = holder(dir.path(), scope(3), 6, &rows);
    let cache = VolumeCache::default();
    let offset = MAX_PAYLOAD as u64;
    assert!(matches!(
        miss(&cache, &early, offset, 1).stage(rows.to_vec(), &bytes),
        Err(CacheReadError::InvalidFrame)
    ));
    miss(&cache, &installed, offset, 1)
        .stage(rows.to_vec(), &bytes)
        .unwrap()
        .publish(&mut [0])
        .unwrap();
    let mut dst = [0x55];
    if let InlineLookup::Hit(read) = cache.inline(&early, Nz::MIN, offset, 1).unwrap() {
        read.publish(&mut dst).unwrap();
    }
    assert_eq!(
        dst,
        [0x55],
        "cached map supplied bytes that a fresh fill rejects"
    );
    for (at, len) in [(0, 0), (0, 1), (offset, 1), (2 * offset, 1)] {
        assert!(matches!(
            miss(&cache, &early, at, len).missing_frames(),
            Err(CacheReadError::WrongView)
        ));
        assert!(matches!(
            miss(&cache, &early, at, len).assemble(),
            Err(CacheReadError::WrongView)
        ));
    }
    assert!(matches!(
        tidefs_delegation_rpc::FrameUse::begin_inline(&early, Nz::MIN, &cache, older.key.ordinal),
        Err(CacheReadError::WrongView)
    ));
    let InlineLookup::Hit(read) = cache.inline(&boundary, Nz::MIN, offset, 1).unwrap() else {
        panic!("fully covered cached map not reused")
    };
    read.publish(&mut dst).unwrap();
    assert_eq!(dst, [0x21]);
    tidefs_delegation_rpc::FrameUse::begin_inline(&boundary, Nz::MIN, &cache, newest.key.ordinal)
        .unwrap()
        .finish()
        .unwrap();
}

#[test]
fn identical_frame_reference_in_another_pool_is_still_a_miss() {
    use tidefs_delegation_rpc::FrameUse;
    let dir = tempfile::tempdir().unwrap();
    let (frame, bytes) = frame(0, 3, 0x71);
    let a = holder(dir.path(), scope(1), 8, &[frame]);
    let b = holder(
        dir.path(),
        Scope {
            pool: [9; 16],
            ..scope(1)
        },
        8,
        &[frame],
    );
    let cache = VolumeCache::default();
    miss(&cache, &a, 0, 1)
        .stage(vec![frame], &bytes)
        .unwrap()
        .publish(&mut [0])
        .unwrap();
    // Install B's complete map, not its payload. The same canonical bytes
    // are already present for A; even the full frame reference is identical.
    miss(&cache, &b, 0, 0)
        .stage(vec![frame], &[])
        .unwrap()
        .publish(&mut [])
        .unwrap();
    let fill = miss(&cache, &b, 0, 1);
    assert_eq!(fill.missing_frames().unwrap(), [frame]);
    let mut read = fill.assemble().unwrap();
    assert_eq!(read.next_frame().unwrap(), Some(frame));
    let peer = FrameUse::begin_inline(&b, Nz::MIN, &cache, 0).unwrap();
    let mut out = [0x55; FRAME_BYTES];
    assert!(matches!(
        peer.encode_cached(&mut out),
        Err(CacheReadError::NotCached)
    ));
    assert_eq!(out, [0x55; FRAME_BYTES]);
    peer.install(&bytes).unwrap();
    read.capture().unwrap();
    let mut dst = [0x55];
    read.finish().unwrap().publish(&mut dst).unwrap();
    assert_eq!(dst, [0x71]);
}

#[test]
fn owned_block_publication_rechecks_the_read_grant() {
    use tidefs_delegation_rpc::{GateError, Recall, INLINE_BLOCK_BYTES};
    let dir = tempfile::tempdir().unwrap();
    let (frame, bytes) = frame(0, 3, 0x31);
    let a = holder(dir.path(), scope(1), 8, &[frame]);
    let b = holder(dir.path(), scope(2), 8, &[frame]);
    let cache = VolumeCache::default();
    let cold = VolumeCache::default();
    let read = |cache, h| {
        miss(cache, h, 0, INLINE_BLOCK_BYTES)
            .stage(vec![frame], &bytes)
            .unwrap()
    };
    let mut owned = read(&cache, &a).publish_owned().unwrap();
    assert_eq!(owned.len(), INLINE_BLOCK_BYTES);
    assert_eq!(&owned[..MAX_PAYLOAD], &[0x31; MAX_PAYLOAD]);
    assert!(owned[MAX_PAYLOAD..].iter().all(|b| *b == 0));
    owned.fill(0x55); // The caller owns a block, not the shared immutable frame.
    let InlineLookup::Hit(hit) = cache.inline(&a, Nz::MIN, 0, INLINE_BLOCK_BYTES).unwrap() else {
        panic!("missing resident block")
    };
    let fill = read(&cold, &a);
    let recall = Recall {
        scope: scope(1),
        grant: Nz::MIN,
        correlation: Nz::new(9).unwrap(),
        term: Nz::MIN,
        config: Nz::MIN,
    };
    assert!(a.recall(&recall).unwrap().is_none());
    assert!(matches!(
        hit.publish_owned(),
        Err(CacheReadError::Gate(GateError::Retired))
    ));
    assert!(a.recall(&recall).unwrap().is_none());
    assert!(matches!(
        fill.publish_owned(),
        Err(CacheReadError::Gate(GateError::Retired))
    ));
    assert!(a.recall(&recall).unwrap().is_some());
    assert!(matches!(
        cold.inline(&b, Nz::MIN, 0, 0).unwrap(),
        InlineLookup::Miss(_)
    ));
    let InlineLookup::Hit(other) = cache.inline(&b, Nz::MIN, 0, 1).unwrap() else {
        panic!("lost other reader's hit")
    };
    assert_eq!(other.publish_owned().unwrap(), [0x31]);
}
