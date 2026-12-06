// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(
    target_os = "linux",
    target_endian = "little",
    feature = "block-volume"
))]
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tidefs_local_member::{
    AttachedVolume, DatasetId, Error, MemberIdentity, MemberReader, RootCopy,
};
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn serve(member: &Path, socket: &Path, floor: u64) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    c.args([
        "block",
        "guest-read-only",
        &format!("{}/{}", "07".repeat(16), "04".repeat(16)),
        "--canonical-member",
        &"08".repeat(16),
        "--minimum-generation",
        &floor.to_string(),
        "--device",
    ])
    .arg(member)
    .arg("--socket")
    .arg(socket);
    c
}
#[test]
#[ignore = "requires fresh ublk capture, QEMU, and the ARM64 virtio-blk driver probe in isolated Linux"]
fn fresh_ublk_cut_reopens_on_the_guest_driver() {
    let input = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let member = input("TIDEFS_TEST_CUT_IMAGE");
    let before = fs::read(&member).unwrap();
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let volume = DatasetId([4; 16]);
    let reader = MemberReader::open(&member, id).unwrap();
    let view = reader.recover_pool(4).unwrap();
    let stamp = view.stamp();
    let floor = stamp.generation.get();
    assert_eq!(view.volume_capacity(volume), Some(131072));
    assert_eq!(
        view.root_pairs()[((floor - 1) % 2) as usize].backup,
        RootCopy::Damaged
    );
    drop(view);
    drop(reader);
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.path().join("vmm.sock");
    // Admission failures must exit without ever exposing an endpoint to the VMM.
    let mut refused = Server(
        serve(&member, &socket, floor + 1)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let wait = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(!socket.exists());
        if let Some(s) = refused.0.try_wait().unwrap() {
            assert!(!s.success());
            break;
        }
        assert!(Instant::now() < wait, "backend did not refuse floor");
        thread::sleep(Duration::from_millis(10));
    }
    let msg = std::io::read_to_string(refused.0.stderr.take().unwrap()).unwrap();
    assert!(msg.contains("RootBelowFloor"), "{msg}");
    let mut backend = Server(serve(&member, &socket, floor).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(backend.0.try_wait().unwrap().is_none() && Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(
        AttachedVolume::open(&member, id, volume, floor),
        Err(Error::MemberBusy)
    ));
    let mut want = vec![0; 131072];
    for (i, b) in want[12288..20480].iter_mut().enumerate() {
        *b = (i % 239) as u8;
    }
    let path = dir.path().join("expected");
    fs::write(&path, want).unwrap();
    let sum = Command::new("sha256sum").arg(path).output().unwrap();
    assert!(sum.status.success());
    let hash = std::str::from_utf8(&sum.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    let mut ident = blake3::Hasher::new_derive_key("TideFS virtio-blk serial v1");
    ident.update(&id.pool);
    ident.update(&volume.0);
    let hex = ident.finalize().to_hex();
    let status = Command::new(input("TIDEFS_TEST_GUEST_PROBE"))
        .arg(input("TIDEFS_TEST_GUEST_KERNEL"))
        .arg(input("TIDEFS_TEST_GUEST_INITRD"))
        .arg(&socket)
        .args(["256", hash, &hex.as_str()[..20]])
        .status()
        .unwrap();
    assert!(status.success(), "virtio-blk probe failed");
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
    assert!(
        fs::read(member).unwrap() == before,
        "read-only guest changed the ublk member"
    );
}
