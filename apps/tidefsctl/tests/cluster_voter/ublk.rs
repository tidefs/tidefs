// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    io::{self, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
};
use tidefs_dataset_catalog::{DatasetFlags, DatasetId, SyncGuarantee};
use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
use tidefs_pool_runtime::PoolRuntime;

fn ublk_slots() -> Vec<String> {
    fs::read_dir("/sys/class/block")
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            name.starts_with("ublkb").then_some(name)
        })
        .collect()
}

fn call(path: &Path, op: u8, sector: u64, data: &[u8]) -> io::Result<Vec<u8>> {
    let mut socket = UnixStream::connect(path)?;
    socket.set_read_timeout(Some(Duration::from_secs(8)))?;
    socket.set_write_timeout(Some(Duration::from_secs(8)))?;
    socket.write_all(&[op])?;
    socket.write_all(&sector.to_le_bytes())?;
    socket.write_all(data)?;
    let mut status = [0; 4];
    socket.read_exact(&mut status)?;
    let errno = i32::from_le_bytes(status);
    if errno != 0 {
        return Err(io::Error::from_raw_os_error(errno));
    }
    let mut out = vec![0; if op == 1 { 4096 } else { 0 }];
    socket.read_exact(&mut out)?;
    Ok(out)
}

fn wait(process: &mut VoterProcess, marker: &str) {
    let end = Instant::now() + Duration::from_secs(25);
    loop {
        let log = fs::read_to_string(&process.log).unwrap();
        assert!(
            process.child.try_wait().unwrap().is_none() && Instant::now() < end,
            "looking for {marker}: {log}"
        );
        if log.contains(marker) {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn clean_stop(mut process: VoterProcess) {
    let pid = rustix::process::Pid::from_raw(process.child.id() as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = process.child.try_wait().unwrap() {
            let log = fs::read_to_string(&process.log).unwrap();
            assert!(
                status.success() && log.contains("writer grant returned at committed index"),
                "{status}: {log}"
            );
            return;
        }
        assert!(
            Instant::now() < end,
            "unclean holder stop: {:?}",
            fs::read_to_string(&process.log)
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "requires an isolated Linux kernel with ublk and mount namespace support"]
fn installed_ublk_writer_handoff_and_committed_data() {
    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED").as_deref(), Ok("1"));
    assert!(Path::new("/dev/ublk-control").exists() && ublk_slots().is_empty());
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    fs::set_permissions(work, fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::setup(work);
    let seed = work.join("seed.img");
    let (pool, root) = make_seed(&seed, 192 << 20);
    for id in 1..=3 {
        fs::copy(&seed, work.join(format!("member-{id}"))).unwrap();
        fs::create_dir(work.join(format!("import-{id}"))).unwrap();
    }
    fs::remove_file(seed).unwrap();
    let deployment = config.volume_deployment(&pool, &root, 64 << 20, [1; 3]);
    let start = |id: u64, create| {
        let voter = config.volume_start(&deployment, id, &work.join(format!("member-{id}")), create);
        // Independent mount namespaces substitute only the host-local import
        // lock here; each voter owns a separate byte-identical initial member.
        let log = work.join(format!("run-{id}-{create}.log"));
        let child = Command::new("unshare")
            .args([
                "-m",
                "sh",
                "-c",
                "mount -o bind \"$1\" /run/tidefs/import || exit; shift; exec \"$@\"",
                "sh",
            ])
            .arg(work.join(format!("import-{id}")))
            .arg(voter.get_program())
            .args(voter.get_args())
            .stdin(Stdio::null())
            .stderr(File::create(&log).unwrap())
            .spawn()
            .unwrap();
        VoterProcess { child, log }
    };
    let mut nodes: Vec<_> = (1..=3).map(|id| start(id, true)).collect();
    assert!(confirmed(&mut nodes, Duration::from_secs(22)).is_some());
    let writer = |n: u8| {
        let holder = work.join(format!("writer-{n}"));
        fs::create_dir(&holder).unwrap();
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = holder.join("s");
        let mut cmd = cli_command();
        cmd.args(["block", "attach-writer", "--deployment"])
            .arg(&deployment)
            .args(["--holder", &format!("{n}9").repeat(16), "--private-key"])
            .arg(work.join(format!("key-{}.der", n + 6)))
            .arg("--state-dir")
            .arg(&holder)
            .arg("--socket")
            .arg(&socket);
        (cmd, holder.join("process.log"), socket)
    };
    let spawn = |(mut cmd, log, socket): (Command, PathBuf, PathBuf)| {
        let child = cmd
            .stdin(Stdio::null())
            .stderr(File::create(&log).unwrap())
            .spawn()
            .unwrap();
        (VoterProcess { child, log }, socket)
    };
    let invalid = work.join("not-a-writer.toml");
    let text = fs::read_to_string(&deployment).unwrap();
    let (other, last) = text.rsplit_once("role = 'writer'").unwrap();
    fs::write(&invalid, format!("{other}role = 'reader'{last}")).unwrap();
    let invalid_socket = work.join("invalid.sock");
    for (file, id, key, why) in [
        (&invalid, "39", 9, "not enrolled as a writer"),
        (&deployment, "29", 7, "private key does not match"),
        (&deployment, "49", 8, "absent from the deployment"),
    ] {
        let out = cli_command()
            .args(["block", "attach-writer", "--deployment"])
            .arg(file)
            .args(["--holder", &id.repeat(16), "--private-key"])
            .arg(work.join(format!("key-{key}.der")))
            .arg("--state-dir")
            .arg(work)
            .arg("--socket")
            .arg(&invalid_socket)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && stderr.contains(why), "{stderr}");
        assert!(!invalid_socket.exists() && ublk_slots().is_empty());
    }
    let reservations = |file: &Path, expected_code: i32| {
        // Use the incumbent's credential, with no holder state or socket.
        let out = cli_command()
            .args(["cluster", "volume-status", "--deployment"])
            .arg(file)
            .args(["--holder", &"19".repeat(16), "--private-key"])
            .arg(work.join("key-7.der"))
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let empty = reservations(&deployment, 0);
    assert_eq!(empty["status"], "confirmed");
    assert_eq!(empty["grants"], serde_json::json!([]));
    assert!(ublk_slots().is_empty());
    let drifted = work.join("drifted-status.toml");
    fs::write(
        &drifted,
        text.replacen("incarnation = 1", "incarnation = 2", 1),
    )
    .unwrap();
    let unknown = reservations(&drifted, 2);
    assert_eq!(unknown["status"], "unknown");
    assert!(unknown.get("grants").is_none());
    let (mut current, socket) = spawn(writer(1));
    wait(&mut current, "managed block endpoint serving");
    assert_eq!(ublk_slots().len(), 1);
    let active = reservations(&deployment, 0);
    assert_eq!(active["grants"].as_array().unwrap().len(), 1);
    assert_eq!(active["grants"][0]["holder"], "19".repeat(16));
    assert_eq!(active["grants"][0]["mode"], "write");
    assert_eq!(active["grants"][0]["recall_requested"], false);
    assert!(active["applied_index"].as_u64().unwrap() > empty["applied_index"].as_u64().unwrap());
    let (mut competing, busy_log, busy_socket) = writer(2);
    let status = competing
        .stderr(File::create(&busy_log).unwrap())
        .status()
        .unwrap();
    assert!(
        !status.success()
            && fs::read_to_string(&busy_log)
                .unwrap()
                .contains("writer grant busy")
    );
    assert!(!busy_socket.exists());
    assert_eq!(ublk_slots().len(), 1);
    let timed = Instant::now();
    let blocks = [0, 7, 8, 1024, 2049, 8191, 8192, 16383];
    let pattern = |block: u64| -> Vec<u8> {
        let mut data = vec![0; 4096];
        blake3::Hasher::new()
            .update(&block.to_le_bytes())
            .finalize_xof()
            .fill(&mut data);
        data
    };
    for block in blocks {
        call(&socket, 2, block, &pattern(block)).unwrap();
    }
    call(&socket, 3, 0, &[]).unwrap();
    println!(
        "{} committed ublk writes and flush in {:?}",
        blocks.len(),
        timed.elapsed()
    );
    clean_stop(current);
    assert!(ublk_slots().is_empty() && !socket.exists());
    drop(nodes);
    let mut nodes: Vec<_> = (1..=3).map(|id| start(id, false)).collect();
    assert!(confirmed(&mut nodes, Duration::from_secs(22)).is_some());
    assert_eq!(
        reservations(&deployment, 0)["grants"],
        serde_json::json!([])
    );
    let (mut successor, next) = spawn(writer(3));
    wait(&mut successor, "managed block endpoint serving");
    let timed = Instant::now();
    for block in blocks {
        assert_eq!(call(&next, 1, block, &[]).unwrap(), pattern(block));
    }
    assert_eq!(call(&next, 1, 1025, &[]).unwrap(), [0; 4096]);
    assert_eq!(
        call(&next, 1, 16384, &[]).unwrap_err().raw_os_error(),
        Some(libc::EINVAL)
    );
    println!(
        "successor read back all blocks and a hole in {:?}",
        timed.elapsed()
    );
    clean_stop(successor);
    assert!(ublk_slots().is_empty() && !next.exists());
}

fn make_seed(seed: &Path, member_bytes: u64) -> (String, String) {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(seed)
        .unwrap()
        .set_len(member_bytes)
        .unwrap();
    let mut runtime = PoolRuntime::open_block_devices(
        seed.parent().unwrap(),
        &[seed.to_owned()],
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .unwrap();
    let dataset = DatasetId::from_bytes([0x34; 16]);
    runtime
        .create_volume(
            "test",
            dataset,
            64 << 20,
            vec![],
            DatasetFlags::default(),
            SyncGuarantee::Local,
        )
        .unwrap();
    let pool: String = runtime
        .pool()
        .pool_guid()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let root = blake3::Hash::from_bytes(runtime.dataset_root(dataset).unwrap().digest).to_string();
    drop(runtime);
    (pool, root)
}
