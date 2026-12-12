// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rcgen::{CertificateParams, KeyPair};
use rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore};
use std::{num::NonZeroU64 as Nz, path::Path};
use tidefs_canonical_frame::{
    encode_into, DatasetId, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES, MAX_PAYLOAD,
};
use tidefs_delegation_rpc::{
    Access, BoundView, CacheReadError, GateError, GrantOffer, Holder, Recall, Scope, VolumeCache,
    VOLUME_BLOCK_BYTES,
};

fn reader(dir: &Path, pool: u8, id: u8, root: u8) -> (Holder, GrantOffer) {
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let scope = Scope {
        pool: [pool; 16],
        dataset: [4; 16],
        holder: [id; 16],
        incarnation: Nz::MIN,
    };
    let holder = Holder::start(
        dir,
        scope,
        RootCertStore::empty(),
        vec![cert.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )
    .unwrap();
    let offer = GrantOffer {
        scope,
        serial: Nz::MIN,
        mode: Access::Read,
        view: BoundView {
            applied_index: Nz::new(8).unwrap(),
            root_digest: [root; 32],
        },
    };
    holder.offer(offer).unwrap();
    (holder, offer)
}

fn witness(root: u8, block: &[u8; VOLUME_BLOCK_BYTES]) -> [FrameRef; 2] {
    std::array::from_fn(|part| {
        encode_into(
            FrameKey {
                kind: Kind::Data,
                object: ObjectId([root; 16]),
                dataset: DatasetId([4; 16]),
                version: 1,
                ordinal: 34 + part as u64,
            },
            block.chunks(MAX_PAYLOAD).nth(part).unwrap(),
            &mut [0; FRAME_BYTES],
        )
        .unwrap()
    })
}

fn copy_fragment(frame: FrameRef, block: &[u8; VOLUME_BLOCK_BYTES], dst: &mut [u8]) {
    dst.copy_from_slice(block.chunks(MAX_PAYLOAD).nth((frame.key.ordinal % 2) as usize).unwrap());
}

#[test]
fn neither_foreign_pool_nor_same_ordinal_under_another_root_hits() {
    let dir = tempfile::tempdir().unwrap();
    let make = |name| {
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        path
    };
    let (a, first) = reader(&make("a"), 3, 1, 21);
    let (b, foreign) = reader(&make("b"), 5, 2, 21);
    let (c, next) = reader(&make("c"), 3, 3, 22);
    let mut block = [0x93; VOLUME_BLOCK_BYTES];
    block[MAX_PAYLOAD..].fill(0x24);
    let mut changed = block;
    changed[0] ^= 1;
    let same_ref = witness(21, &block);
    let same_ordinal = witness(22, &changed);
    let cache = VolumeCache::default();
    cache.set_frame_limit(2).unwrap();
    let read = |h: &Holder, o, refs, bytes: &[u8; VOLUME_BLOCK_BYTES]| {
        let mut fetched = Vec::new();
        let result = cache.prepare_witnessed_block(h, o, refs, |part, dst| {
            fetched.push(part);
            copy_fragment(part, bytes, dst);
            Ok::<(), CacheReadError>(())
        }).unwrap().publish_owned().unwrap();
        assert_eq!(result, bytes.as_slice());
        fetched
    };
    assert_eq!(read(&a, first, same_ref, &block), same_ref);
    assert!(read(&a, first, same_ref, &block).is_empty());
    assert_eq!(read(&b, foreign, same_ref, &block), same_ref);
    assert_eq!(read(&c, next, same_ordinal, &changed), same_ordinal);
    // Neither foreign witness is reused; both bypass the warm original pair.
    assert!(read(&a, first, same_ref, &block).is_empty());
    assert_eq!(read(&b, foreign, same_ref, &block), same_ref);
    assert_eq!(read(&b, foreign, same_ref, &block), same_ref);
    assert!(read(&b, foreign, same_ref, &block).is_empty());
    assert_eq!(read(&a, first, same_ref, &block), same_ref);
}

#[test]
fn recalled_owned_read_returns_no_bytes_and_warms_no_cache() {
    let first = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let (a, oa) = reader(first.path(), 3, 1, 21);
    let (b, ob) = reader(other.path(), 3, 2, 21);
    let block = [0x93; VOLUME_BLOCK_BYTES];
    let refs = witness(21, &block);
    let warm = VolumeCache::default();
    let cold = VolumeCache::default();
    let fill = |r, dst: &mut [u8]| {
        copy_fragment(r, &block, dst);
        Ok::<(), CacheReadError>(())
    };
    let mut owned = warm.prepare_witnessed_block(&a, oa, refs, fill).unwrap().publish_owned().unwrap();
    assert_eq!(owned, block);
    owned.fill(0x55);
    let unexpected = |_, _: &mut [u8]| -> Result<(), CacheReadError> { panic!("lost cache hit") };
    let hit = warm.prepare_witnessed_block(&a, oa, refs, unexpected).unwrap();
    let miss = cold.prepare_witnessed_block(&a, oa, refs, fill).unwrap();
    let recall = Recall {
        scope: oa.scope,
        grant: oa.serial,
        correlation: Nz::new(9).unwrap(),
        term: Nz::MIN,
        config: Nz::MIN,
    };
    assert!(a.recall(&recall).unwrap().is_none());
    assert!(matches!(hit.publish_owned(), Err(CacheReadError::Gate(GateError::Retired))));
    assert!(a.recall(&recall).unwrap().is_none());
    assert!(matches!(miss.publish_owned(), Err(CacheReadError::Gate(GateError::Retired))));
    assert!(a.recall(&recall).unwrap().is_some());
    let mut fetched = Vec::new();
    let recovered = cold.prepare_witnessed_block(&b, ob, refs, |r, dst| {
        fetched.push(r);
        fill(r, dst)
    }).unwrap().publish_owned().unwrap();
    assert_eq!(recovered, block);
    assert_eq!(fetched, refs);
    assert_eq!(warm.prepare_witnessed_block(&b, ob, refs, unexpected).unwrap().publish_owned().unwrap(), block);
}
