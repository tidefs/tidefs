// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rcgen::{CertificateParams, KeyPair};
use rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore};
use std::{fs::OpenOptions, num::NonZeroU64, os::unix::fs::FileExt, path::Path};
use tidefs_canonical_frame::{DatasetId, FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
use tidefs_delegation_rpc::{
    Access, BoundView, CacheReadError, GateError, GrantOffer, Holder, Recall, Scope, VolumeCache,
};
use tidefs_local_member::{LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};
const DATASET: DatasetId = DatasetId([4; 16]);
const POOL: [u8; 16] = [3; 16];
fn nz(i: u64) -> NonZeroU64 {
    NonZeroU64::new(i).unwrap()
}
fn member(path: &Path, id: u8, byte: u8) -> MemberReader {
    let extra_len = if id == 2 { MAX_PAYLOAD + 1 } else { 1 };
    let id = MemberIdentity {
        pool: POOL,
        member: [id; 16],
    };
    let mut p =
        LocalPool::create_new(path, id, 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64).unwrap();
    // Give B a longer preceding allocation without changing target frame versions.
    let scratch = DatasetId([6; 16]);
    p.create_volume(scratch, 2 * FRAME_BYTES as u64).unwrap();
    p.write_volume(scratch, 0, &vec![0x31; extra_len]).unwrap();
    p.create_volume(DATASET, 4 * FRAME_BYTES as u64).unwrap();
    p.write_volume(DATASET, 0, &[byte; MAX_PAYLOAD + 2])
        .unwrap();
    drop(p);
    MemberReader::open(path, id).unwrap()
}
// Locate target data independently of allocator order in a disposable member.
fn data_offsets(path: &Path) -> Vec<u64> {
    let file = OpenOptions::new().read(true).open(path).unwrap();
    let mut offsets = Vec::new();
    for i in 0..48 {
        let at = LABEL_AREA_BYTES + i * FRAME_BYTES as u64;
        let mut h = [0; HEADER_BYTES];
        file.read_exact_at(&mut h, at).unwrap();
        if &h[..8] == b"TIDEFRM\0" && h[10..12] == [1, 0] && h[48..64] == DATASET.0 {
            offsets.push(at);
        }
    }
    assert_eq!(offsets.len(), 2);
    offsets
}

#[test]
fn recall_between_fill_and_copy_discards_the_reply_and_the_fill() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member-a");
    let a = member(&path, 1, 7);
    let b = member(&dir.path().join("member-b"), 2, 7);
    let c = member(&dir.path().join("member-c"), 3, 9);
    let va = a.recover_pool(0).unwrap();
    let vb = b.recover_pool(0).unwrap();
    let vc = c.recover_pool(0).unwrap();
    let a = va.volume_projection(DATASET).unwrap();
    let b = vb.volume_projection(DATASET).unwrap();
    let c = vc.volume_projection(DATASET).unwrap();
    assert_ne!(va.stamp().digest, vb.stamp().digest);
    assert_eq!(a.digest(), b.digest());
    assert_ne!(a.digest(), c.digest());
    let scope = Scope {
        pool: POOL,
        dataset: DATASET.0,
        holder: [5; 16],
        incarnation: nz(1),
    };
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let h = Holder::start(
        dir.path(),
        scope,
        RootCertStore::empty(),
        vec![cert.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )
    .unwrap();
    let o = GrantOffer {
        scope,
        serial: nz(7),
        mode: Access::Read,
        view: BoundView {
            applied_index: nz(10),
            root_digest: b.digest(),
        },
    };
    let r = Recall {
        scope,
        grant: o.serial,
        correlation: nz(11),
        term: nz(1),
        config: nz(1),
    };
    h.offer(o).unwrap();
    let cache = VolumeCache::default();
    assert!(matches!(
        cache.prepare(&h, o.serial, &c, 0, 1),
        Err(CacheReadError::WrongView)
    ));
    assert!(matches!(
        cache.prepare(&h, o.serial, &a, u64::MAX, 1),
        Err(CacheReadError::Range)
    ));
    let mut buf = [0xaa; 4];
    cache
        .prepare(&h, o.serial, &a, 0, 4)
        .unwrap()
        .publish(&mut buf)
        .unwrap();
    assert_eq!(buf, [7; 4]);
    cache
        .prepare(&h, o.serial, &a, (MAX_PAYLOAD * 2 - 2) as u64, 4)
        .unwrap()
        .publish(&mut buf)
        .unwrap();
    assert_eq!(buf, [0; 4]); // allocated tail into a hole
                             // A distinct cache has only the first chunk. Stage its second chunk but do
                             // not publish. Recall must prevent both delivery and subsequent reuse.
    let sparse = VolumeCache::default();
    sparse
        .prepare(&h, o.serial, &a, 0, 4)
        .unwrap()
        .publish(&mut buf)
        .unwrap();
    let waiting = sparse
        .prepare(&h, o.serial, &a, (MAX_PAYLOAD - 2) as u64, 4)
        .unwrap();
    let places = data_offsets(&path);
    assert_ne!(places, data_offsets(&dir.path().join("member-b")));
    let bad = OpenOptions::new().write(true).open(&path).unwrap();
    for at in places {
        bad.write_all_at(&[0xff], at + HEADER_BYTES as u64).unwrap();
    }
    assert!(a.chunk(0).unwrap().unwrap().read_verified().is_err());
    sparse
        .prepare(&h, o.serial, &a, 0, 4)
        .unwrap()
        .publish(&mut buf)
        .unwrap();
    assert_eq!(buf, [7; 4]); // served from the verified first chunk
    assert!(h.recall(&r).unwrap().is_none());
    assert!(matches!(
        sparse.prepare(&h, o.serial, &a, 0, 4),
        Err(CacheReadError::Gate(_))
    ));
    buf = [0xaa; 4];
    assert!(matches!(
        waiting.publish(&mut buf),
        Err(CacheReadError::Gate(GateError::Retired))
    ));
    assert_eq!(buf, [0xaa; 4]);
    assert!(h.recall(&r).unwrap().is_some());
    let next = GrantOffer { serial: nz(8), ..o };
    h.offer(next).unwrap();
    assert!(matches!(
        sparse.prepare(&h, next.serial, &a, MAX_PAYLOAD as u64, 1),
        Err(CacheReadError::Member(_))
    ));
    sparse
        .prepare(&h, next.serial, &b, (MAX_PAYLOAD - 2) as u64, 4)
        .unwrap()
        .publish(&mut buf)
        .unwrap();
    assert_eq!(buf, [7; 4]);
    assert!(h
        .recall(&Recall {
            grant: next.serial,
            ..r
        })
        .unwrap()
        .is_some());
    let latest = GrantOffer {
        serial: nz(9),
        view: BoundView {
            root_digest: c.digest(),
            applied_index: nz(12),
        },
        ..o
    };
    h.offer(latest).unwrap();
    assert!(matches!(
        sparse.prepare(&h, latest.serial, &a, 0, 4),
        Err(CacheReadError::WrongView)
    ));
    sparse
        .prepare(&h, latest.serial, &c, 0, 4)
        .unwrap()
        .publish(&mut buf)
        .unwrap();
    assert_eq!(buf, [9; 4]);
}

#[test]
fn inline_map_omission_is_not_a_hole_and_corrupt_frames_never_warm_cache() {
    use tidefs_canonical_frame::{encode_into, volume_root, FrameKey, Kind, ObjectId};
    use tidefs_delegation_rpc::{InlineLookup, INLINE_BYTES};
    let tmp = tempfile::tempdir().unwrap();
    let scope = Scope {
        pool: POOL,
        dataset: DATASET.0,
        holder: [5; 16],
        incarnation: nz(1),
    };
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let h = Holder::start(
        tmp.path(),
        scope,
        RootCertStore::empty(),
        vec![cert.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )
    .unwrap();
    let mut frame = [0; FRAME_BYTES];
    let key = FrameKey {
        dataset: DATASET,
        object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
        kind: Kind::Data,
        ordinal: 0,
        version: 3,
    };
    let reference = encode_into(key, &[42; MAX_PAYLOAD], &mut frame).unwrap();
    let offer = GrantOffer {
        scope,
        serial: nz(1),
        mode: Access::Read,
        view: BoundView {
            applied_index: nz(4),
            root_digest: volume_root(POOL, DATASET, INLINE_BYTES, [&reference].into_iter()),
        },
    };
    h.offer(offer).unwrap();
    let cache = VolumeCache::default();
    let miss = || match cache.inline(&h, offer.serial, 0, 4).unwrap() {
        InlineLookup::Miss(f) => f,
        _ => panic!("malformed reply installed"),
    };
    assert!(matches!(
        miss().stage(vec![], &[]),
        Err(CacheReadError::WrongView)
    ));
    let mut bad = frame;
    bad[HEADER_BYTES] ^= 1;
    assert!(miss().stage(vec![reference], &bad).is_err());
    assert!(miss().stage(vec![reference, reference], &frame).is_err());
    assert!(miss().stage(vec![reference], &frame[..4095]).is_err());
    let mut wrong = reference;
    wrong.key.dataset = DatasetId([7; 16]);
    assert!(miss().stage(vec![wrong], &frame).is_err());
    let mut dst = [0; 4];
    miss()
        .stage(vec![reference], &frame)
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(dst, [42; 4]);
    assert!(matches!(
        cache.inline(&h, offer.serial, 0, 4),
        Ok(InlineLookup::Hit(_))
    ));
}

#[test]
fn witnessed_block_is_atomic_across_mismatch_and_recall() {
    use tidefs_canonical_frame::{encode_into, FrameKey, Kind, ObjectId};
    let dir = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let scope = Scope {
        pool: POOL,
        dataset: DATASET.0,
        holder: [21; 16],
        incarnation: nz(1),
    };
    let h = Holder::start(
        dir.path(),
        scope,
        RootCertStore::empty(),
        vec![cert.der().clone()],
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )
    .unwrap();
    let o = GrantOffer {
        scope,
        serial: nz(4),
        mode: Access::Read,
        view: BoundView {
            applied_index: nz(12),
            root_digest: [31; 32],
        },
    };
    h.offer(o).unwrap();
    let mut block = [0x93; 4096];
    block[MAX_PAYLOAD..].fill(0x24);
    let refs = std::array::from_fn(|part| {
        let chunk = block.chunks(MAX_PAYLOAD).nth(part).unwrap();
        encode_into(
            FrameKey {
                kind: Kind::Data,
                object: ObjectId([9; 16]),
                dataset: DATASET,
                version: 1,
                ordinal: 8190 + part as u64,
            },
            chunk,
            &mut [0; FRAME_BYTES],
        )
        .unwrap()
    });
    let fill = |r: tidefs_canonical_frame::FrameRef, dst: &mut [u8]| {
        dst.copy_from_slice(
            block
                .chunks(MAX_PAYLOAD)
                .nth((r.key.ordinal % 2) as usize)
                .unwrap(),
        );
        Ok::<(), CacheReadError>(())
    };
    let cache = VolumeCache::default();
    let mut dst = [0x11; 4096];
    let wrong = cache.prepare_witnessed_block(&h, o, refs, |r, dst| {
        fill(r, dst)?;
        if r == refs[1] {
            dst[0] ^= 1;
        }
        Ok::<(), CacheReadError>(())
    });
    assert!(matches!(wrong, Err(CacheReadError::InvalidFrame)));
    let mut cold = Vec::new();
    cache
        .prepare_witnessed_block(&h, o, refs, |r, dst| {
            cold.push(r.key.ordinal);
            fill(r, dst)
        })
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(
        cold,
        [8190, 8191],
        "failed capture did not retain the first fragment"
    );
    assert_eq!(dst, block);

    // Make the head the sole resident fragment. At one slot a cold
    // publication retains the tail; the next publication can append the head
    // behind it at two slots. Shrinking then evicts that older tail.
    let small = VolumeCache::default();
    for slots in [1, 2] {
        small.set_frame_limit(slots).unwrap();
        small
            .prepare_witnessed_block(&h, o, refs, fill)
            .unwrap()
            .publish(&mut dst)
            .unwrap();
    }
    small.set_frame_limit(1).unwrap();
    let prepared = small
        .prepare_witnessed_block(&h, o, refs, |r, dst| {
            assert_eq!(r, refs[1], "the head must already be captured");
            // Enforce eviction during the missing tail's fetch, before any
            // caller byte is published. The head no longer lives in cache.
            small.set_frame_limit(0)?;
            fill(r, dst)
        })
        .unwrap();
    dst.fill(0x11);
    prepared.publish(&mut dst).unwrap();
    assert_eq!(dst, block);

    for _ in 0..2 {
        let mut fetched = Vec::new();
        let exact = small
            .prepare_witnessed_block(&h, o, refs, |r, dst| {
                fetched.push(r.key.ordinal);
                fill(r, dst)
            })
            .unwrap()
            .publish_owned()
            .unwrap();
        assert_eq!(fetched, [8190, 8191]);
        assert_eq!(exact, block);
    }

    let cache = VolumeCache::default();
    let recall = Recall {
        scope,
        grant: o.serial,
        correlation: nz(13),
        config: nz(1),
        term: nz(1),
    };
    let prepared = cache
        .prepare_witnessed_block(&h, o, refs, |r, dst| {
            fill(r, dst)?;
            if r == refs[0] {
                assert!(h.recall(&recall).unwrap().is_none());
            }
            Ok::<(), CacheReadError>(())
        })
        .unwrap();
    dst.fill(0x11);
    assert!(matches!(
        prepared.publish(&mut dst),
        Err(CacheReadError::Gate(GateError::Retired))
    ));
    assert_eq!(dst, [0x11; 4096]);
    assert!(
        h.recall(&recall).unwrap().is_some(),
        "no work remains after attempted publication"
    );
}
