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
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tidefs_local_member::{
    AttachedVolume, DatasetId, Error, LocalPool, MemberIdentity, MemberReader, RootCopy,
};
#[path = "support/ublk.rs"]
mod ublk;
use ublk::Server;
fn serve(member: &Path, socket: &Path, floor: u64, volume: DatasetId) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    c.args([
        "block",
        "guest-read-only",
        &format!("{}/{:032x}", "07".repeat(16), u128::from_be_bytes(volume.0)),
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
fn watch_names(socket: &Path) -> rustix::fd::OwnedFd {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(
        &watch,
        socket.parent().unwrap(),
        WatchFlags::CREATE | WatchFlags::MOVED_TO,
    )
    .unwrap();
    watch
}
fn expect_no_socket(
    mut command: Command,
    socket: &Path,
    reason: &str,
    watch: &rustix::fd::OwnedFd,
) {
    let mut refused = Server(command.stderr(Stdio::piped()).spawn().unwrap());
    let wait = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(!socket.exists());
        if let Some(s) = refused.0.try_wait().unwrap() {
            assert!(!s.success());
            break;
        }
        assert!(Instant::now() < wait, "backend did not refuse {reason}");
        thread::sleep(Duration::from_millis(10));
    }
    let msg = std::io::read_to_string(refused.0.stderr.take().unwrap()).unwrap();
    assert!(msg.contains(reason), "{msg}");
    assert!(!socket.exists());
    // Polling alone misses a bind immediately followed by unlink. Both callers
    // use a private directory with no concurrent creators.
    let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
    let mut names = rustix::fs::inotify::Reader::new(watch, &mut buffer);
    assert!(
        matches!(names.next(), Err(rustix::io::Errno::WOULDBLOCK)),
        "refused export published a name"
    );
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
    let status = |path: &Path| {
        let out = ublk::offline_status(path, floor);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let inspected = status(&member);
    let digest = inspected["root_digest"].as_str().unwrap();
    assert_eq!(inspected["generation"], floor);
    // Advance a separate copy: the inspected root is now a real retained
    // predecessor that still satisfies the floor. Keep the crash image intact.
    let advanced = dir.path().join("advanced");
    fs::copy(&member, &advanced).unwrap();
    drop(LocalPool::import(&advanced, id, floor).unwrap());
    let newer = status(&advanced);
    assert_eq!(newer["generation"], floor + 1);
    assert_ne!(newer["root_digest"], digest);
    let advanced_before = fs::read(&advanced).unwrap();
    let socket = dir.path().join("vmm.sock");
    let watch = watch_names(&socket);
    expect_no_socket(
        serve(&member, &socket, floor + 1, volume),
        &socket,
        "RootBelowFloor",
        &watch,
    );
    let mut stale = serve(&advanced, &socket, floor, volume);
    stale.args(["--expected-root-digest", digest]);
    expect_no_socket(stale, &socket, "RootDigestMismatch", &watch);
    // A pin confirms the root before interpreting a dataset ID in its catalog.
    let absent = DatasetId([0xfe; 16]);
    for (pin, reason) in [
        (digest, "RootDigestMismatch"),
        (newer["root_digest"].as_str().unwrap(), "VolumeNotFound"),
    ] {
        let mut missing = serve(&advanced, &socket, floor, absent);
        missing.args(["--expected-root-digest", pin]);
        expect_no_socket(missing, &socket, reason, &watch);
    }
    assert!(fs::read(&advanced).unwrap() == advanced_before);
    let mut backend = Server(
        serve(&member, &socket, floor, volume)
            .arg("--expected-root-digest")
            .arg(digest)
            .spawn()
            .unwrap(),
    );
    let end = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(backend.0.try_wait().unwrap().is_none() && Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
    let mut names = rustix::fs::inotify::Reader::new(&watch, &mut buffer);
    assert_eq!(
        names.next().unwrap().file_name().unwrap().to_bytes(),
        b"vmm.sock"
    );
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
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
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
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use std::os::unix::net::{UnixListener, UnixStream};
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(
        &watch,
        dir.path(),
        WatchFlags::CREATE | WatchFlags::MOVED_TO,
    )
    .unwrap();
    let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
    let mut events = inotify::Reader::new(&watch, &mut buffer);
    let stale = || {
        let refused = command(&"00".repeat(32)).output().unwrap();
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success() && error.contains("RootDigestMismatch"),
            "{error}"
        );
    };
    stale();
    assert!(
        matches!(events.next(), Err(rustix::io::Errno::WOULDBLOCK)),
        "stale writer published a socket name"
    );
    assert!(fs::read(&member).unwrap() == before);
    let occupied = UnixListener::bind(&socket).unwrap();
    assert_eq!(
        events.next().unwrap().file_name().unwrap().to_bytes(),
        b"writer.sock"
    );
    stale(); // Storage refusal takes precedence even when the name is already in use.
    let busy = command(hex.as_str()).output().unwrap();
    assert!(
        !busy.status.success()
            && String::from_utf8_lossy(&busy.stderr).contains("Address already in use")
    );
    assert!(matches!(events.next(), Err(rustix::io::Errno::WOULDBLOCK)));
    let client = UnixStream::connect(&socket).unwrap();
    drop(occupied.accept().unwrap());
    drop(client);
    assert!(fs::read(&member).unwrap() == before);
    drop(occupied);
    fs::remove_file(&socket).unwrap();
    // Make the first repair/publication write return EFBIG rather than kill
    // the child. This is a normal error after reservation, not a crash or rollback test.
    let admitted = command(hex.as_str());
    let failed = Command::new("prlimit")
        .args([
            "--fsize=0:0",
            "--",
            "sh",
            "-c",
            "trap '' XFSZ || exit 70; exec \"$@\"",
            "sh",
        ])
        .arg(admitted.get_program())
        .args(admitted.get_args())
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(
        failed.status.code().is_some()
            && !failed.status.success()
            && error.contains("File too large"),
        "{error}"
    );
    assert_eq!(
        events.next().unwrap().file_name().unwrap().to_bytes(),
        b"writer.sock"
    );
    assert!(!socket.exists());
    assert!(fs::read(&member).unwrap() == before);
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
    let host_attach = |floor, digest: &str| {
        let mut c = ublk::export_command(&member, volume, floor, None);
        c.args(["--expected-root-digest", digest]);
        c
    };
    // The guest is idle at its completion marker but still owns the writer.
    let held = fs::read(&member).unwrap();
    ublk::expect_refused(host_attach(floor, hex.as_str()), "MemberBusy");
    assert!(fs::read(&member).unwrap() == held);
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
    // Use the operator-visible root, not a reconstruction from the guest I/O.
    let status = ublk::offline_status(&member, floor);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    let next = report["generation"].as_u64().unwrap();
    let pin = report["root_digest"].as_str().unwrap();
    assert_eq!(next, recovered.generation.get());
    assert_eq!(
        pin,
        blake3::Hash::from_bytes(recovered.digest).to_hex().as_str()
    );
    let fresh = dir.path().join("recovered.sock");
    let read_at = |digest: &str| {
        let mut c = serve(&member, &fresh, floor, volume);
        c.args(["--expected-root-digest", digest]);
        c
    };
    // The pre-write root passes the same floor but no longer names this tip.
    let watch = watch_names(&fresh);
    expect_no_socket(read_at(hex.as_str()), &fresh, "RootDigestMismatch", &watch);
    assert!(
        fs::read(&member).unwrap() == stable,
        "refused read-only pin changed the member"
    );
    let mut reader = Server(read_at(pin).spawn().unwrap());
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
    ublk::expect_refused(host_attach(floor, hex.as_str()), "RootDigestMismatch");
    assert!(
        fs::read(&member).unwrap() == stable,
        "stale guest pin changed member"
    );
    let (host, dev, sys) = ublk::wait_for_export(Server(host_attach(next, pin).spawn().unwrap()));
    assert_eq!(fs::read_to_string(sys.join("size")).unwrap().trim(), "256");
    use std::os::unix::fs::FileExt;
    let mut actual = vec![0; want.len()];
    dev.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(
        sha(&actual),
        digest,
        "host did not serve the guest's acknowledged image"
    );
    // Keep the guest page intact and fill a separate hole through the host.
    const OFFSET: usize = 65536;
    want[OFFSET..OFFSET + 4096].fill(0xa6);
    dev.write_all_at(&want[OFFSET..OFFSET + 4096], OFFSET as u64)
        .unwrap();
    dev.sync_all().unwrap();
    drop(dev);
    ublk::stop_export(host);
    let disk = ReadOnlyVolume::open(&member, id, volume, next + 2).unwrap();
    assert_eq!(disk.stamp().generation.get(), next + 2);
    assert!(
        disk.read(0, want.len()).unwrap() == want,
        "guest or host data lost on reopen"
    );
    println!("Pinned host ublk recovered guest generation {next} and reopened its own acknowledged generation {}",disk.stamp().generation);
    println!("Guest direct OUT acknowledged without a flush; killed writer and recovered generation {} SHA256 {digest}",recovered.generation);
}
