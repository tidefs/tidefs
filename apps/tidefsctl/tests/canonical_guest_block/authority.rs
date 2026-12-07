// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
const FIX: &str = "../../crates/tidefs-local-member/tests/fixtures";
const TIP: &str = "2e71a4a739893f3ff1d183f0b4f3302091d961e270f4f524e2d9d3993f48a8c0";
#[test]
#[ignore = "requires private TMPDIR with fs-verity, fsverity, guest kernel and initrd"]
fn cold_pack_is_required_before_publishing_the_guest_disk() {
    cold_pack(false)
}
#[test]
#[ignore = "requires private TMPDIR with fs-verity and a guest initrd containing the direct probe"]
fn inherited_pack_stays_pinned_during_live_guest_writer_reuse() {
    cold_pack(true)
}
fn cold_pack(writer: bool) {
    let t = tempfile::tempdir().unwrap();
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let member = t.path().join("member");
    let socket = t.path().join("sock");
    let dir = t.path().join("tier");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let pack = dir.join("tidefs-authority-1.tpack");
    let fixture = |ext: &str| {
        zstd::decode_all(
            fs::File::open(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(FIX)
                    .join(format!("external-volume-after-reuse.{ext}.zst")),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let m = fixture("img");
    let p = fixture("tpack");
    assert!(!m.chunks_exact(4096).any(|s| s == &p[4096..]));
    fs::write(&member, &m).unwrap();
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let volume = DatasetId([4; 16]);
    let cmd = |tier: bool, pin: &str| {
        let mut c = guest_server(&member, &socket, 73, volume, writer);
        if tier {
            c.arg("--authoritative-pack-dir").arg(&dir);
        }
        c.args(["--expected-root-digest", pin]);
        c
    };
    let refuse = |tier, pin: &str, reason: &str| {
        expect_no_socket(cmd(tier, pin), &socket, reason, &watch_names(&socket))
    };
    let seal = || {
        assert!(Command::new("fsverity")
            .arg("enable")
            .arg(&pack)
            .status()
            .unwrap()
            .success())
    };
    assert!(matches!(
        LocalPool::import(&member, id, 0),
        Err(Error::UnsupportedBacking)
    ));
    refuse(false, TIP, "UnsupportedBacking");
    refuse(true, TIP, "No such file");
    fs::write(&pack, &p).unwrap();
    refuse(true, TIP, "InvalidPack");
    let mut wrong_member = p.clone();
    wrong_member[32] ^= 1;
    fs::write(&pack, &wrong_member).unwrap();
    seal();
    refuse(true, TIP, "InvalidPack");
    fs::remove_file(&pack).unwrap();
    let mut bad = p.clone();
    bad[4096 + tidefs_canonical_frame::HEADER_BYTES] ^= 1;
    fs::write(&pack, &bad).unwrap();
    seal();
    refuse(true, TIP, "DigestMismatch");
    fs::remove_file(&pack).unwrap();
    fs::write(&pack, &p).unwrap();
    seal();
    refuse(true, &"00".repeat(32), "RootDigestMismatch");
    if writer {
        let missing_pin = AttachedVolume::open_scheduled_with_pack(
            &member,
            id,
            volume,
            73.into(),
            Some(&dir),
            |_| Ok(()),
            |_| -> Result<(), Error> { panic!("must not reserve") },
        );
        assert!(matches!(missing_pin, Err(Error::RootDigestMismatch)));
        let held = MemberReader::open_with_authoritative_pack(&member, id, &dir).unwrap();
        refuse(true, TIP, "MemberBusy");
        drop(held);
        let held = tidefs_local_member::PackDirectory::open(&dir).unwrap();
        refuse(true, TIP, "MemberBusy");
        drop(held);
    }
    assert!(
        fs::read(&member).unwrap() == m,
        "refused admission changed member"
    );
    let mut backend = Server(cmd(true, TIP).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(8);
    while !socket.exists() {
        assert!(backend.0.try_wait().unwrap().is_none() && Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    let mut h = blake3::Hasher::new_derive_key("TideFS virtio-blk serial v1");
    h.update(&id.pool).update(&volume.0);
    let hex = h.finalize().to_hex();
    assert!(matches!(
        tidefs_local_member::PackDirectory::open(&dir),
        Err(Error::MemberBusy)
    ));
    if writer {
        assert!(matches!(
            MemberReader::open_with_authoritative_pack(&member, id, &dir),
            Err(Error::MemberBusy)
        ));
        super::reclaim::run_direct_probe(&socket, "sealed-pack", &hex.as_str()[..20]);
    } else {
        verify_snapshot(&member, id, &dir, volume);
        let status = Command::new(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../validation/guest-block/probe.sh"),
        )
        .arg(std::env::var_os("TIDEFS_TEST_GUEST_KERNEL").unwrap())
        .arg(std::env::var_os("TIDEFS_TEST_GUEST_INITRD").unwrap())
        .arg(&socket)
        .args([
            "40",
            "ab29d3f6e2386782db6e6f1215c5f436063361b40dab0bb5cd80c5a694fabd6d",
            &hex.as_str()[..20],
        ])
        .status()
        .unwrap();
        assert!(status.success());
    }
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(s) = backend.0.try_wait().unwrap() {
            assert!(s.success());
            break;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket.exists());
    assert!(fs::read(&pack).unwrap() == p);
    let after = fs::read(&member).unwrap();
    if !writer {
        assert!(after == m);
        return;
    }
    assert_eq!(after.len(), m.len());
    let changed = m
        .chunks_exact(4096)
        .zip(after.chunks_exact(4096))
        .skip(256)
        .take(48)
        .filter(|(a, b)| a.iter().any(|&v| v != 0) && a != b)
        .count();
    assert!(changed > 0);
    assert!(!after.chunks_exact(4096).any(|s| s == &p[4096..]));
    verify_snapshot(&member, id, &dir, volume);
    let r = MemberReader::open_with_authoritative_pack(&member, id, &dir).unwrap();
    let v = r.recover_pool(138).unwrap();
    assert_eq!(v.stamp().generation.get(), 73 + 1 + 64);
    let mut image = vec![0; 5 * 4096];
    image[..4096].fill(128);
    image[8192..12288].fill(0x96);
    assert!(v.read_volume(volume, 0, image.len()).unwrap() == image);
    eprintln!("generation 138: {changed} occupied arena slots changed; packed frame stayed external, live and snapshot images verified");
}

fn verify_snapshot(member: &Path, id: MemberIdentity, dir: &Path, volume: DatasetId) {
    let r = MemberReader::open_with_authoritative_pack(member, id, dir).unwrap();
    let v = r.recover_pool(73).unwrap();
    let mut saved = vec![0; 5 * 4096];
    saved[8192..12288].fill(0x35);
    assert!(
        v.read_volume_snapshot(volume, [5; 16], 0, saved.len())
            .unwrap()
            == saved
    );
}
