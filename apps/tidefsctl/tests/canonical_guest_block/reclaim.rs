// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_local_member::LABEL_AREA_BYTES;
#[test]
#[ignore = "requires QEMU and a disposable kernel/initrd with the direct writer probe"]
fn guest_writer_reuses_slots_on_the_original_linux_block_fd() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let member = dir.path().join("member");
    let socket = dir.path().join("writer.sock");
    let size = 2 * LABEL_AREA_BYTES + 72 * 4096;
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let volume = DatasetId([4; 16]);
    let mut p = LocalPool::create_reclaimable(&member, id, size).unwrap();
    p.create_volume(volume, 131072).unwrap();
    p.write_volume(volume, 0, &[0x5b; 4096]).unwrap();
    p.write_volume(volume, 65536, &[0x37; 4096]).unwrap();
    drop(p);
    let snap = [6; 16];
    LocalPool::snapshot_volume_offline(&member, id, 0, volume, snap).unwrap();
    let mut p = LocalPool::import(&member, id, 0).unwrap();
    let tip = p.write_volume(volume, 0, &[0x79; 4096]).unwrap();
    drop(p);
    let before = fs::read(&member).unwrap();
    let old = (LABEL_AREA_BYTES as usize..(size - LABEL_AREA_BYTES) as usize)
        .step_by(4096)
        .filter(|off| {
            let h = *off + tidefs_canonical_frame::HEADER_BYTES;
            before[h..h + 256] == [0x79; 256]
        })
        .collect::<Vec<_>>();
    assert!(!old.is_empty());
    let mut ident = blake3::Hasher::new_derive_key("TideFS virtio-blk serial v1");
    ident.update(&id.pool).update(&volume.0);
    let hex = ident.finalize().to_hex();
    let serial = &hex.as_str()[..20];
    let mut backend = Server(
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([
                "block",
                "guest-writable",
                &format!("{}/{}", "07".repeat(16), "04".repeat(16)),
                "--canonical-member",
                &"08".repeat(16),
                "--minimum-generation",
                &tip.generation.to_string(),
                "--expected-root-digest",
                blake3::Hash::from_bytes(tip.digest).to_hex().as_str(),
                "--socket",
            ])
            .arg(&socket)
            .arg("--device")
            .arg(&member)
            .spawn()
            .unwrap(),
    );
    let end = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(backend.0.try_wait().unwrap().is_none() && Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    run_direct_probe(&socket, "reclaim", serial);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = backend.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket.exists());
    let after = fs::read(&member).unwrap();
    assert_eq!(after.len(), size as usize);
    let reused = old
        .into_iter()
        .find(|&off| before[off..off + 4096] != after[off..off + 4096])
        .expect("original occupied slot not reused");
    let r = MemberReader::open(&member, id).unwrap();
    let v = r.recover_pool(tip.generation.get()).unwrap();
    assert_eq!(v.stamp().generation.get(), tip.generation.get() + 1 + 64);
    let mut image = vec![0; 131072];
    image[..4096].fill(64);
    image[65536..69632].fill(0x37);
    assert!(v.read_volume(volume, 0, 131072).unwrap() == image);
    image[..4096].fill(0x5b);
    assert!(v.read_volume_snapshot(volume, snap, 0, 131072).unwrap() == image);
    eprintln!("guest writer reused occupied member offset {reused}; recovered both 128 KiB images");
}

pub(super) fn run_direct_probe(socket: &Path, probe: &str, serial: &str) {
    let c = guest_vmm(
        socket,
        &format!("tidefs_probe={probe} tidefs_serial={serial}"),
    );
    let r = Command::new("timeout")
        .args(["-k", "5", "90"])
        .arg(c.get_program())
        .args(c.get_args())
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&r.stdout);
    let err = String::from_utf8_lossy(&r.stderr);
    assert!(
        r.status.success() && out.lines().any(|l| l == "guest-block probe exit=0"),
        "{out}\n{err}"
    );
    let marker = out
        .lines()
        .find(|l| l.starts_with("guest reclaim: 64 overwrites,"))
        .expect("direct FD evidence");
    eprintln!("{marker}");
}
