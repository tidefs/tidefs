// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
const FIX: &str = "../../crates/tidefs-local-member/tests/fixtures";
const TIP: &str = "2e71a4a739893f3ff1d183f0b4f3302091d961e270f4f524e2d9d3993f48a8c0";
#[test]
#[ignore = "requires private TMPDIR with fs-verity, fsverity, guest kernel and initrd"]
fn cold_pack_is_required_before_publishing_the_guest_disk() {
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
        let mut c = serve(&member, &socket, 73, volume);
        if tier {
            c.arg("--authoritative-pack-dir").arg(&dir);
        }
        c.args(["--expected-root-digest", pin]);
        c
    };
    let refuse = |tier, pin, reason| {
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
    let mut backend = Server(cmd(true, TIP).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(8);
    while !socket.exists() {
        assert!(backend.0.try_wait().unwrap().is_none() && Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    let r = MemberReader::open_with_authoritative_pack(&member, id, &dir).unwrap();
    let v = r.recover_pool(73).unwrap();
    let mut saved = vec![0; 5 * 4096];
    saved[8192..12288].fill(0x35);
    assert!(
        v.read_volume_snapshot(volume, [5; 16], 0, saved.len())
            .unwrap()
            == saved
    );
    assert!(matches!(
        tidefs_local_member::PackDirectory::open(&dir),
        Err(Error::MemberBusy)
    ));
    drop(r);
    let mut h = blake3::Hasher::new_derive_key("TideFS virtio-blk serial v1");
    h.update(&id.pool).update(&volume.0);
    let hex = h.finalize().to_hex();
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
    assert!(fs::read(&member).unwrap() == m && fs::read(&pack).unwrap() == p);
}
