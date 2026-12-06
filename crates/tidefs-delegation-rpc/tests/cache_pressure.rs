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
fn holder(dir: &Path, id: u8, r: &FrameRef) -> Holder {
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let scope = Scope {
        pool: POOL,
        dataset: DS.0,
        holder: [id; 16],
        incarnation: Nz::MIN,
    };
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
            applied_index: Nz::new(8).unwrap(),
            root_digest: volume_root(POOL, DS, INLINE_BYTES, [r].into_iter()),
        },
    })
    .unwrap();
    h
}
fn frame(byte: u8) -> (FrameRef, [u8; FRAME_BYTES]) {
    let mut b = [0; FRAME_BYTES];
    let r = encode_into(
        FrameKey {
            dataset: DS,
            object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
            kind: Kind::Data,
            ordinal: 1,
            version: 3,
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
    let (ra, ba) = frame(0xaa);
    let (rb, bb) = frame(0xbb);
    assert_eq!(ra.key, rb.key);
    assert_ne!(ra.digest, rb.digest);
    let a = holder(dir.path(), 1, &ra);
    let b = holder(dir.path(), 2, &rb);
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
    read.capture().unwrap();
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
