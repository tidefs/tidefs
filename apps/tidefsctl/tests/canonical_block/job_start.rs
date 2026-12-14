// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::os::unix::{
    fs::{FileTypeExt, MetadataExt},
    net::UnixListener,
};
use std::process::Stdio;

#[test]
fn canonical_block_job_clients_refuse_a_full_connect_queue_without_sending() {
    use rustix::net::{bind, connect, listen, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    use std::{io::Read, net::Shutdown, os::unix::net::UnixStream};

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("job.sock");
    let addr = SocketAddrUnix::new(&path).unwrap();
    let socket = || socket_with(AddressFamily::UNIX, SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None).unwrap();
    let listener = socket();
    bind(&listener, &addr).unwrap();
    listen(&listener, 0).unwrap();
    // Linux admits one pending connection at backlog zero. Hold it until
    // each CLI exits; accepting early would let the old connect proceed.
    let waiting = socket();
    connect(&waiting, &addr).unwrap();
    assert_eq!(connect(&socket(), &addr).unwrap_err(), rustix::io::Errno::AGAIN);
    let instance = "21".repeat(16);
    let snapshot = "42".repeat(16);
    let mut outcomes = Vec::new();
    for args in [
        vec!["reclaim", "pause", "--instance", &instance],
        vec!["snapshot", &snapshot, "--instance", &instance, "--expected-generation", "1"],
        vec!["snapshot-status", &snapshot, "--instance", &instance],
    ] {
        let output = Command::new("timeout")
            .args(["--kill-after=1s", "3s", env!("CARGO_BIN_EXE_tidefsctl"), "block"])
            .args(&args).arg("--socket").arg(&path).arg("--json").output().unwrap();
        outcomes.push((args[0], output));
    }
    let listener = UnixListener::from(listener);
    let (mut accepted, _) = listener.accept().unwrap();
    let waiting = UnixStream::from(waiting);
    waiting.shutdown(Shutdown::Write).unwrap();
    accepted.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    assert_eq!(accepted.read(&mut [0]).unwrap(), 0);
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    let codes = outcomes.iter().map(|(command, output)| (*command, output.status.code())).collect::<Vec<_>>();
    assert!(codes.iter().all(|(_, code)| *code == Some(1)), "{codes:?}");
    for (command, output) in outcomes {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(output.stdout.is_empty(), "{command}: {output:?}");
        assert!(diagnostic.contains("block job socket queue is full; no request sent"), "{command}: {diagnostic}");
    }
}

#[test]
#[ignore = "requires isolated Linux ublk, a C compiler and local TMPDIR"]
fn live_block_snapshot_waits_for_a_delayed_member_barrier() {
    delayed_capture(false);
}

#[test]
#[ignore = "requires isolated Linux ublk, a C compiler and local TMPDIR"]
fn live_block_snapshot_can_be_observed_after_the_capture_reply_times_out() {
    delayed_capture(true);
}

fn delayed_capture(observe: bool) {
    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(), Ok("1"));
    let directory = tempfile::tempdir().unwrap();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let member = directory.path().join("member");
    let socket = directory.path().join("job.sock");
    let arm = directory.path().join("barrier.arm");
    let marker = directory.path().join("barrier.delayed");
    let library = directory.path().join("barrier.so");
    assert!(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&library)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../validation/guest-block/delay-snapshot-barrier.c",
        ))
        .args(if observe { ["-DTIDEFS_TEST_SNAPSHOT_DELAY_MS=11500"] } else { ["-DTIDEFS_TEST_SNAPSHOT_DELAY_MS=1500"] })
        .arg("-ldl").status().unwrap().success());

    let mut pool = LocalPool::create_replayable(&member, ID, 4 << 20).unwrap();
    let mut tip = pool.create_volume(VOL, 8192).unwrap();
    let id = [0x62; 16];
    let snapshot = "62".repeat(16);
    let other = tidefs_local_member::DatasetId([0x19; 16]);
    if observe {
        tip = pool.create_volume(other, 8192).unwrap();
    }
    drop(pool);
    if observe {
        // A snapshot with the same ID on a different volume is not ours.
        tip = LocalPool::snapshot_volume_offline(&member, ID, tip.generation.get(), other, id).unwrap();
    }
    let mut attach = export_command(&member, VOL, tip.generation.get(), None);
    attach.arg("--job-socket").arg(&socket)
        .env("LD_PRELOAD", &library)
        .env("TIDEFS_TEST_SNAPSHOT_MEMBER", &member)
        .env("TIDEFS_TEST_SNAPSHOT_DELAY_ARM", &arm)
        .env("TIDEFS_TEST_SNAPSHOT_DELAY_MARKER", &marker);
    let (owner, dev, sys) = wait_for_device(Server(attach.spawn().unwrap()), true);
    let direct = OpenOptions::new().read(true).write(true).custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd())).unwrap();
    let status = cli(&["block", "reclaim", "status", "--json", "--socket", socket.to_str().unwrap()]);
    let generation = status["generation"].as_u64().unwrap();
    let instance = status["instance"].as_str().unwrap();
    let observation = |token: &str| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["block", "snapshot-status", &snapshot, "--instance", token, "--socket"])
            .arg(&socket).arg("--json").output().unwrap()
    };
    let bytes = Page([0x6a; 4096]);
    direct.write_all_at(&bytes.0, 0).unwrap();
    let diskseq = fs::read_to_string(sys.join("diskseq")).unwrap();
    if observe {
        let before = fs::read(&member).unwrap();
        let absent = observation(instance);
        assert!(absent.status.success(), "{absent:?}");
        let report: serde_json::Value = serde_json::from_slice(&absent.stdout).unwrap();
        assert_eq!(report["instance"], instance);
        assert_eq!(report["snapshot_id"], snapshot);
        assert_eq!(report["present"], false);
        assert!(report["captured_generation"].is_null());
        assert_eq!(report["observed_generation"], generation);
        assert_eq!(fs::read(&member).unwrap(), before, "status checkpointed a pending write");
    }
    // The dirty write is acknowledged. Only the next real member fdatasync
    // on this idle attachment is delayed, with no modification to its result.
    File::create_new(&arm).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "block", "snapshot", &snapshot, "--expected-generation", &generation.to_string(),
            "--instance", status["instance"].as_str().unwrap(), "--socket",
        ]).arg(&socket).arg("--json").output().unwrap();
    let observed = if observe {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("snapshot result unknown") && diagnostic.contains("block snapshot-status"), "{diagnostic}");
        assert!(marker.is_file() && !arm.exists(), "delay did not run: {output:?}");
        let deadline = Instant::now() + Duration::from_secs(8);
        // First join the capture on the same socket. It may still be unwinding
        // from the timed-out reply. Only status is retried.
        let present = loop {
            let result = observation(instance);
            if result.status.success() {
                break result;
            }
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(Instant::now() < deadline && (stderr.contains("snapshot status unavailable") || stderr.contains("live writer busy")), "lost live snapshot observation: {result:?}");
            thread::sleep(Duration::from_millis(20));
        };
        let report: serde_json::Value = serde_json::from_slice(&present.stdout).unwrap();
        assert_eq!(report["instance"], instance);
        assert_eq!(report["snapshot_id"], snapshot);
        assert_eq!(report["present"], true);
        assert_eq!(report["captured_generation"], generation + 1);
        assert_eq!(report["observed_generation"], generation + 2);
        assert!(report.get("published_generation").is_none());
        let before = fs::read(&member).unwrap();
        let stale = observation(&"00".repeat(16));
        assert_eq!(stale.status.code(), Some(1), "{stale:?}");
        assert!(stale.stdout.is_empty() && String::from_utf8_lossy(&stale.stderr).contains("stale attachment instance"), "{stale:?}");
        let full = File::options().write(true).open("/dev/full").unwrap();
        let blocked = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["block", "snapshot-status", &snapshot, "--instance", instance, "--socket"])
            .arg(&socket).stdout(Stdio::from(full)).output().unwrap();
        assert_eq!(blocked.status.code(), Some(1), "{blocked:?}");
        assert!(String::from_utf8_lossy(&blocked.stderr).contains("failed to write live snapshot status to stdout"), "{blocked:?}");
        assert_eq!(fs::read(&member).unwrap(), before);
        assert_eq!(fs::read_to_string(sys.join("diskseq")).unwrap(), diskseq);
        Some(report)
    } else {
        None
    };
    drop(direct);
    drop(dev);
    stop_export(owner);

    assert!(marker.is_file() && !arm.exists(), "delay did not run: {output:?}");
    let reader = MemberReader::open(&member, ID).unwrap();
    let view = reader.recover_pool(generation + 2).unwrap();
    assert_eq!(view.stamp().generation.get(), generation + 2);
    assert_eq!(view.read_volume_snapshot(VOL, id, 0, bytes.0.len()).unwrap(), bytes.0);
    if let Some(report) = observed {
        assert_eq!(report["observed_root_digest"], blake3::Hash::from_bytes(view.stamp().digest).to_hex().as_str());
        assert_eq!(view.read_volume_snapshot(other, id, 0, bytes.0.len()).unwrap(), [0; 4096]);
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["instance"], status["instance"]);
    assert_eq!(receipt["snapshot_id"], snapshot);
    assert_eq!(receipt["captured_generation"], generation + 1);
    assert_eq!(receipt["published_generation"], generation + 2);
    assert_eq!(receipt["root_digest"], blake3::Hash::from_bytes(view.stamp().digest).to_hex().as_str());
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn live_block_snapshot_recovers_the_exact_capture_after_stdout_failure() {
    let delivery = [false, true].map(|json| {
        assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(), Ok("1"));
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let member = directory.path().join("member");
        let socket = directory.path().join("job.sock");
        let mut pool = LocalPool::create_replayable(&member, ID, 4 << 20).unwrap();
        let tip = pool.create_volume(VOL, 8192).unwrap();
        drop(pool);
        let mut attach = export_command(&member, VOL, tip.generation.get(), None);
        attach.arg("--job-socket").arg(&socket);
        let (owner, dev, _) = wait_for_device(Server(attach.spawn().unwrap()), true);
        let direct = OpenOptions::new().read(true).write(true).custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", dev.as_raw_fd())).unwrap();
        let status = || cli(&["block", "reclaim", "status", "--json", "--socket", socket.to_str().unwrap()]);
        let before = status();
        let generation = before["generation"].as_u64().unwrap();
        let instance = before["instance"].as_str().unwrap().to_owned();
        let bytes = Page([if json { 0x57 } else { 0x36 }; 4096]);
        direct.write_all_at(&bytes.0, 0).unwrap();
        assert_eq!(status()["generation"], generation);
        let id = [0x29; 16];
        let snapshot = "29".repeat(16);
        let capture = |expected: u64| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let full = File::options().write(true).open("/dev/full").unwrap();
                let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
                command.args([
                    "block", "snapshot", &snapshot, "--expected-generation", &expected.to_string(),
                    "--instance", &instance, "--socket",
                ]).arg(&socket);
                if json {
                    command.arg("--json");
                }
                let output = command.stdout(Stdio::from(full)).output().unwrap();
                if !String::from_utf8_lossy(&output.stderr).contains("live writer busy") {
                    break output;
                }
                assert!(Instant::now() < deadline, "{output:?}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let confirmation = capture(generation);
        let captured = generation + 1;
        let published = generation + 2;
        let after = status();
        assert_eq!(after["instance"], instance);
        assert_eq!(after["generation"], published);
        let duplicate = capture(published);
        assert_eq!(status()["generation"], published);
        drop(direct);
        drop(dev);
        stop_export(owner);

        let reader = MemberReader::open(&member, ID).unwrap();
        let view = reader.recover_pool(published).unwrap();
        let stamp = view.stamp();
        assert_eq!(stamp.generation.get(), published);
        assert_eq!(view.read_volume_snapshot(VOL, id, 0, bytes.0.len()).unwrap(), bytes.0);
        assert_eq!(view.volume_snapshots().map(|(volume, id, g, _)| (volume, id, g.get())).collect::<Vec<_>>(),
            [(VOL, id, captured)]);
        let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
        let expected = format!("attachment instance {instance} confirmed: Snapshot {snapshot} captured generation {captured}. Published generation {published} ({digest}).");
        (confirmation, duplicate, expected)
    });
    for (confirmation, duplicate, expected) in &delivery {
        let stderr = String::from_utf8_lossy(&confirmation.stderr);
        assert_eq!(confirmation.status.code(), Some(1), "{delivery:?}");
        assert!(stderr.starts_with("tidefsctl block snapshot: failed to write live snapshot receipt to stdout:"), "{stderr}");
        assert!(stderr.contains(expected) && !stderr.contains("panicked"), "{stderr}");
        let refused = String::from_utf8_lossy(&duplicate.stderr);
        assert_eq!(duplicate.status.code(), Some(1), "{refused}");
        assert!(refused.contains("snapshot already exists") && !refused.contains("confirmed"), "{refused}");
    }
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn reclaim_stdout_failure_keeps_confirmed_change_on_the_same_attachment() {
    let (f, initial) = Fixture::with_slots(192, Some(2));
    let (owner, dev, direct) = f.attach(
        initial["generation"].as_u64().unwrap(),
        initial["root_digest"].as_str().unwrap(),
    );
    let before = f.job("status", None);
    assert_eq!(before["paused"], false);
    let instance = before["instance"].as_str().unwrap();
    let invoke = |action: &str, token: Option<&str>, json: bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let full = File::options().write(true).open("/dev/full").unwrap();
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.args(["block", "reclaim", action, "--socket"]).arg(&f.sock);
            if let Some(token) = token {
                command.args(["--instance", token]);
            }
            if json {
                command.arg("--json");
            }
            let result = command.stdout(Stdio::from(full)).output().unwrap();
            if !String::from_utf8_lossy(&result.stderr).contains("live writer busy") {
                break result;
            }
            assert!(Instant::now() < deadline, "{result:?}");
            thread::sleep(Duration::from_millis(5));
        }
    };
    let status = invoke("status", None, false);
    let pause = invoke("pause", Some(instance), false);
    let paused = f.job("status", None);
    let refusal = invoke("resume", Some(&"00".repeat(16)), true);
    let still_paused = f.job("status", None);
    let resume = invoke("resume", Some(instance), true);
    let resumed = f.job("status", None);
    drop(direct);
    drop(dev);
    stop_export(owner);

    for (observation, expected) in [(&paused, true), (&still_paused, true), (&resumed, false)] {
        assert_eq!(observation["paused"], expected, "{observation}");
        for field in ["pool_id", "member_id", "volume_id", "instance", "generation", "owner_pid"] {
            assert_eq!(observation[field], before[field], "{field}: {observation}");
        }
    }
    for (output, required) in [
        (status, "failed to write live reclaim status to stdout"),
        (refusal, "stale attachment instance"),
        (pause, "owner confirmed pause"),
        (resume, "owner confirmed resume"),
    ] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{required}: {stderr}");
        assert!(stderr.contains(required) && !stderr.contains("panicked"), "{stderr}");
        let confirmed = required.starts_with("owner confirmed");
        assert_eq!(stderr.contains("inspect `block reclaim status` on the same socket before retrying"), confirmed, "{stderr}");
        if confirmed {
            for identity in ["pool_id", "member_id", "volume_id", "instance"] {
                assert!(stderr.contains(before[identity].as_str().unwrap()), "{identity}: {stderr}");
            }
            assert!(stderr.contains(&format!("generation {}", before["generation"])), "{stderr}");
            assert!(stderr.contains(if required.ends_with("pause") { "paused: true" } else { "paused: false" }), "{stderr}");
        } else {
            assert!(!stderr.contains("owner confirmed"), "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn refused_queue_cannot_capture_or_recycle_through_node_jobs() {
    let (f, initial) = Fixture::with_slots(192, Some(2));
    let (owner, dev, direct) = f.attach(
        initial["generation"].as_u64().unwrap(),
        initial["root_digest"].as_str().unwrap(),
    );
    direct.write_all_at(&Page([0x11; 4096]).0, 0).unwrap();
    let status = f.job("status", None);
    f.snap(
        &"09".repeat(16),
        status["instance"].as_str().unwrap(),
        status["generation"].as_u64().unwrap(),
    );
    direct.write_all_at(&Page([0x33; 4096]).0, 0).unwrap();
    direct.sync_all().unwrap();
    drop(direct);
    drop(dev);
    stop_export(owner);
    let before = {
        let r = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        r.recover_pool(0).unwrap().stamp()
    };
    assert!(f.tier.read_dir().unwrap().next().is_none());
    let digest = blake3::Hash::from_bytes(before.digest).to_hex();
    let parent = File::open(f.sock.parent().unwrap()).unwrap();
    let private = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
    let foreign = UnixListener::bind(private.join(f.sock.file_name().unwrap())).unwrap();
    let inode = f.sock.symlink_metadata().unwrap().ino();
    drop(foreign); // A stopped external service is not TideFS's to remove.
    let attempt = f.command(before.generation.get(), digest.as_str()).output().unwrap();
    assert!(!attempt.status.success());
    assert!(String::from_utf8_lossy(&attempt.stderr).contains("Address already in use"));
    assert_eq!(f.sock.symlink_metadata().unwrap().ino(), inode);
    fs::remove_file(&f.sock).unwrap();

    let gate = f._dir.path().join("queue-gate");
    fs::create_dir(&gate).unwrap();
    let library = gate.join("queue.so");
    assert!(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&library)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../validation/auxiliary-project-quota/refuse-queue-open.c",
        ))
        .arg("-ldl")
        .status()
        .unwrap()
        .success());
    let log = gate.join("attach.log");
    let debug = File::create_new(&log).unwrap();
    let mut refused = Server(
        f.command(before.generation.get(), digest.as_str())
            .env("LD_PRELOAD", &library)
            .env("TIDEFS_TEST_QUEUE_GATE", &gate)
            .stdout(debug.try_clone().unwrap())
            .stderr(debug)
            .spawn()
            .unwrap(),
    );
    let end = Instant::now() + Duration::from_secs(8);
    let queue = loop {
        if let Ok(name) = fs::read_to_string(gate.join("ready")) {
            if name.ends_with('\n') {
                break PathBuf::from(name.trim());
            }
        }
        assert!(Instant::now() < end && refused.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(5));
    };
    assert!(queue.metadata().unwrap().file_type().is_char_device());
    let id = queue.file_name().unwrap().to_str().unwrap().strip_prefix("ublkc").unwrap();
    let sys = Path::new("/sys/class/block").join(format!("ublkb{id}"));
    assert!(!sys.exists());
    assert!(f.sock.symlink_metadata().unwrap().file_type().is_socket());
    let early = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["block", "reclaim", "status", "--json", "--socket"])
        .arg(&f.sock)
        .output()
        .unwrap();
    if early.status.success() {
        // Negative control: use the actual prematurely issued instance to
        // measure both possible durable effects before refusing the queue.
        let status: serde_json::Value = serde_json::from_slice(&early.stdout).unwrap();
        let token = status["instance"].as_str().unwrap();
        f.snap(&"17".repeat(16), token, status["generation"].as_u64().unwrap());
        f.job("recycle-one", Some(token));
        let published = f.wait("complete");
        assert!(!sys.exists());
        eprintln!("unserved instance committed snapshot and pack through generation {}", published["generation"]);
    }
    File::create_new(gate.join("refuse")).unwrap();
    assert_eq!(refused.0.wait().unwrap().code(), Some(1));
    assert!(!sys.exists() && !f.sock.exists());
    assert!(!fs::read_to_string(&log).unwrap().contains("tidefs ublk carrier: serving"));
    let introduced = f.tier.read_dir().unwrap().count();
    assert!(!early.status.success() && early.stdout.is_empty() && introduced == 0,
            "unserved socket issued a receipt; {introduced} pack names survived refusal");
    let selected = {
        let r = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let v = r.recover_pool(before.generation.get()).unwrap();
        // Startup itself may publish takeover; the forbidden snapshot must
        // not appear in that selected root or change previous contents.
        assert!(matches!(v.read_volume_snapshot(VOL, [0x17; 16], 0, 4096),
                         Err(tidefs_local_member::Error::SnapshotNotFound)));
        assert_eq!(v.read_volume_snapshot(VOL, [9; 16], 0, 4096).unwrap(), [0x11; 4096]);
        assert_eq!(v.read_volume(VOL, 0, 4096).unwrap(), [0x33; 4096]);
        v.stamp()
    };
    let (mut owner, dev, direct) = f.attach(
        selected.generation.get(),
        blake3::Hash::from_bytes(selected.digest).to_hex().as_str(),
    );
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    let inode = f.sock.symlink_metadata().unwrap().ino();
    let attempt = f.command(
        selected.generation.get(),
        blake3::Hash::from_bytes(selected.digest).to_hex().as_str(),
    ).output().unwrap();
    assert!(!attempt.status.success());
    assert_eq!(f.sock.symlink_metadata().unwrap().ino(), inode);
    assert_eq!(f.job("status", None)["instance"], token);
    f.job("recycle-one", Some(token));
    f.wait("complete");
    let pack = f.tier.join("tidefs-bank-0.tpack");
    assert!(tidefs_linux_fsverity::enforced(&File::open(&pack).unwrap()).unwrap());
    let packed = fs::read(&pack).unwrap();
    assert_eq!(packed.len(), 8192);
    let rdev = direct.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let member = fs::read(&f.member).unwrap();
    let mut sources = member
        .chunks_exact(4096)
        .enumerate()
        .filter(|(_, bytes)| *bytes == &packed[4096..]);
    let source = sources.next().unwrap().0 * 4096;
    assert!(sources.next().is_none());
    for value in 1..=96 {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            match direct.write_at(&Page([value; 4096]).0, 16384) {
                Ok(4096) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) && Instant::now() < end => {
                    thread::sleep(Duration::from_millis(10));
                }
                r => panic!("churn {value}: {r:?}"),
            }
        }
    }
    direct.sync_all().unwrap();
    let mut page = Page([0; 4096]);
    direct.read_exact_at(&mut page.0, 0).unwrap();
    assert_eq!(page.0, [0x33; 4096]);
    assert_eq!(fs::read_to_string(seq).unwrap(), diskseq);
    let after = fs::read(&f.member).unwrap();
    assert_eq!(after.len(), member.len());
    assert!(after[source..source + 4096] != packed[4096..], "packed source was not reused");
    let captured = f.job("status", None)["generation"].as_u64().unwrap();
    f.snap(&"17".repeat(16), token, captured);
    let generation = f.job("status", None)["generation"].as_u64().unwrap();
    assert_eq!(generation, captured + 1);
    owner.0.kill().unwrap();
    assert_eq!(owner.0.wait().unwrap().signal(), Some(9));
    drop(direct);
    drop(dev);
    let r = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let v = r.recover_pool(generation).unwrap();
    let mut expected = [0; 20480];
    expected[..4096].fill(0x33);
    expected[16384..].fill(96);
    assert_eq!(v.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    assert_eq!(v.read_volume_snapshot(VOL, [0x17; 16], 0, expected.len()).unwrap(), expected);
    expected[..4096].fill(0x11);
    expected[16384..].fill(0);
    assert_eq!(v.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    let stamp = v.stamp();
    drop(v);
    drop(r);
    assert_eq!(f.sock.symlink_metadata().unwrap().ino(), inode);
    // Same path, freshly issued authority; the interrupted owner must not
    // be able to dispatch work against the recovered attachment.
    let (reopened, dev, direct) = f.attach(
        stamp.generation.get(),
        blake3::Hash::from_bytes(stamp.digest).to_hex().as_str(),
    );
    let status = f.job("status", None);
    assert_ne!(status["instance"], token);
    let stale = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["block", "reclaim", "pause", "--instance", token, "--socket"])
        .arg(&f.sock)
        .output()
        .unwrap();
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale attachment instance"));
    assert_eq!(f.job("status", None)["paused"], false);
    direct.read_exact_at(&mut page.0, 16384).unwrap();
    assert_eq!(page.0, [96; 4096]);
    drop(direct);
    drop(dev);
    stop_export(reopened);
    assert!(!f.sock.exists());
    eprintln!("refused attachment left no job effects; accepted owner reused member offset {source} and recovered exact at {generation}");
}
