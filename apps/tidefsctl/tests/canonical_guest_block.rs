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

#[test]
#[ignore = "requires fresh ublk capture, QEMU, and disposable ARM64 guest kernel/initrd"]
fn completed_guest_write_survives_backend_kill_without_guest_flush() {
    use std::os::unix::process::ExitStatusExt;
    use tidefs_local_member::ReadOnlyVolume;
    let input = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    // Never open the producer's evidence for writing; take over only its disposable copy.
    let member = dir.path().join("member");
    fs::copy(input("TIDEFS_TEST_CUT_IMAGE"), &member).unwrap();
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let volume = DatasetId([4; 16]);
    let tip = MemberReader::open(&member, id)
        .unwrap()
        .recover_root(4)
        .unwrap()
        .stamp;
    let floor = tip.generation.get();
    let hex = blake3::Hash::from_bytes(tip.digest).to_hex();
    let mut ident = blake3::Hasher::new_derive_key("TideFS virtio-blk serial v1");
    ident.update(&id.pool);
    ident.update(&volume.0);
    let ident = ident.finalize().to_hex();
    let serial = &ident.as_str()[..20];
    let mut want = vec![0; 131072];
    for (i, b) in want[12288..20480].iter_mut().enumerate() {
        *b = (i % 239) as u8;
    }
    let sha = |bytes: &[u8]| {
        let p = dir.path().join("expected");
        fs::write(&p, bytes).unwrap();
        let sum = Command::new("sha256sum").arg(p).output().unwrap();
        assert!(sum.status.success());
        String::from_utf8(sum.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned()
    };
    let source = sha(&want[12288..16384]);
    want.copy_within(12288..16384, 32768);
    let digest = sha(&want);
    let socket = dir.path().join("writer.sock");
    let command = |root: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        c.args([
            "block",
            "guest-writable",
            &format!("{}/{}", "07".repeat(16), "04".repeat(16)),
            "--canonical-member",
            &"08".repeat(16),
            "--minimum-generation",
            &floor.to_string(),
            "--expected-root-digest",
            root,
            "--device",
        ])
        .arg(&member)
        .arg("--socket")
        .arg(&socket);
        c
    };
    let before = fs::read(&member).unwrap();
    let refused = command(&"00".repeat(32)).output().unwrap();
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr).contains("RootDigestMismatch")
    );
    assert!(!socket.exists());
    assert!(fs::read(&member).unwrap() == before);
    fs::write(&socket, b"occupied").unwrap();
    assert!(!command(hex.as_str()).output().unwrap().status.success());
    assert_eq!(fs::read(&socket).unwrap(), b"occupied");
    assert!(fs::read(&member).unwrap() == before);
    fs::remove_file(&socket).unwrap();
    let mut backend = Server(command(hex.as_str()).spawn().unwrap());
    let wait = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(backend.0.try_wait().unwrap().is_none() && Instant::now() < wait);
        thread::sleep(Duration::from_millis(10));
    }
    let log = dir.path().join("serial.log");
    let stdout = fs::File::create(&log).unwrap();
    let stderr = stdout.try_clone().unwrap();
    let mut qemu = Command::new("qemu-system-aarch64");
    qemu.args(["-nodefaults", "-no-user-config", "-no-reboot"])
        .args([
            "-machine",
            "virt,accel=tcg,memory-backend=ram",
            "-cpu",
            "max",
            "-smp",
            "1",
            "-m",
            "256M",
        ])
        .args(["-object", "memory-backend-memfd,id=ram,size=256M,share=on"])
        .args([
            "-display", "none", "-monitor", "none", "-serial", "stdio", "-nic", "none",
        ])
        .arg("-kernel")
        .arg(input("TIDEFS_TEST_GUEST_KERNEL"))
        .arg("-initrd")
        .arg(input("TIDEFS_TEST_GUEST_INITRD"));
    let cmdline=format!("console=ttyAMA0 rdinit=/init panic=-1 loglevel=3 tidefs_probe=cut-writer tidefs_serial={serial} tidefs_source={source}");
    qemu.arg("-append")
        .arg(cmdline)
        .arg("-chardev")
        .arg(format!("socket,id=tide,path={}", socket.display()))
        .args([
            "-device",
            "vhost-user-blk-pci,chardev=tide,num-queues=1,queue-size=128,disable-legacy=on",
        ]);
    let mut guest = Server(
        qemu.stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .unwrap(),
    );
    let marker = format!("guest-block direct-write-completed serial={serial} sha256={source}");
    let wait = Instant::now() + Duration::from_secs(90);
    loop {
        let out = fs::read(&log).unwrap();
        let out = String::from_utf8_lossy(&out);
        if out.lines().any(|l| l == marker) {
            break;
        }
        assert!(
            guest.0.try_wait().unwrap().is_none()
                && backend.0.try_wait().unwrap().is_none()
                && Instant::now() < wait,
            "guest did not confirm direct OUT: {out}"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(
        MemberReader::open(&member, id),
        Err(Error::MemberBusy)
    ));
    backend.0.kill().unwrap();
    assert_eq!(backend.0.wait().unwrap().signal(), Some(9));
    drop(guest);
    let disk = ReadOnlyVolume::open(&member, id, volume, floor + 2).unwrap();
    let recovered = disk.stamp();
    assert!(
        disk.read(0, want.len()).unwrap() == want,
        "guest write did not recover exactly"
    );
    drop(disk);
    let stable = fs::read(&member).unwrap();
    let fresh = dir.path().join("recovered.sock");
    let mut reader = Server(
        serve(&member, &fresh, recovered.generation.get())
            .spawn()
            .unwrap(),
    );
    let wait = Instant::now() + Duration::from_secs(10);
    while !fresh.exists() {
        assert!(reader.0.try_wait().unwrap().is_none() && Instant::now() < wait);
        thread::sleep(Duration::from_millis(10));
    }
    let result = Command::new(input("TIDEFS_TEST_GUEST_PROBE"))
        .arg(input("TIDEFS_TEST_GUEST_KERNEL"))
        .arg(input("TIDEFS_TEST_GUEST_INITRD"))
        .arg(&fresh)
        .args(["256", &digest, serial])
        .status()
        .unwrap();
    assert!(result.success());
    let wait = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = reader.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < wait);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(fs::read(&member).unwrap() == stable);
    println!("Guest direct OUT acknowledged without a flush; killed writer and recovered generation {} SHA256 {digest}",recovered.generation);
}
