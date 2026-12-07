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
    let reserved: [_; 3] = std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let ingress = reserved.each_ref().map(|p| p.local_addr().unwrap());
    drop(reserved);
    let seed = work.join("seed.img");
    let (pool, root) = make_seed(&seed, 192 << 20);
    for id in 1..=3 {
        fs::copy(&seed, work.join(format!("member-{id}"))).unwrap();
        fs::create_dir(work.join(format!("import-{id}"))).unwrap();
    }
    fs::remove_file(seed).unwrap();
    let start = |id: u64, create| {
        let mut voter = config.command_with_root(id, create, &pool, &root);
        voter
            .args(["--volume", "test", "--devices"])
            .arg(work.join(format!("member-{id}")))
            .arg("--holder-service-address")
            .arg(ingress[(id - 1) as usize].to_string())
            .arg("--holder-service-certificate")
            .arg(work.join(format!("leaf-{}.der", id + 3)))
            .arg("--holder-service-key")
            .arg(work.join(format!("key-{}.der", id + 3)))
            .args([
                "--holder-service-incarnation",
                "1",
                "--writer-id",
                &"19".repeat(16),
                &"29".repeat(16),
                &"39".repeat(16),
                "--writer-incarnation",
                "1",
                "1",
                "1",
            ])
            .arg("--writer-certificate")
            .args((7..=9).map(|id| work.join(format!("leaf-{id}.der"))));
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
    let target = format!("{pool}/{}", "34".repeat(16));
    let writer = |n: u8| {
        let holder = work.join(format!("writer-{n}"));
        fs::create_dir(&holder).unwrap();
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o700)).unwrap();
        // socket path remains within sockaddr_un's Linux length bound.
        let socket = holder.join("s");
        let config_path = holder.join("config.json");
        let peers: Vec<_> = ingress
            .iter()
            .enumerate()
            .map(|(i, address)| {
                serde_json::json!({
                    "address": address, "name": "localhost", "incarnation": 1,
                    "certificate": work.join(format!("leaf-{}.der", i+4)),
                })
            })
            .collect();
        let config = serde_json::json!({
            "genesis": root, "volume_bytes": 64 << 20, "ca": work.join("root.der"), "peers": peers,
            "writer_id": format!("{n}9").repeat(16), "writer_incarnation": 1,
            "writer_certificate": work.join(format!("leaf-{}.der", n+6)),
            "writer_key": work.join(format!("key-{}.der", n+6)), "state_dir": holder, "socket": socket,
        });
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&config_path)
            .unwrap()
            .write_all(config.to_string().as_bytes())
            .unwrap();
        let mut cmd = cli_command();
        cmd.args(["block", "attach", &target, "--cluster", "--cluster-config"])
            .arg(config_path);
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
    let (mut current, socket) = spawn(writer(1));
    wait(&mut current, "managed block endpoint serving");
    assert_eq!(ublk_slots().len(), 1);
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

// Only the fixture constructs common initial media. Every subsequent open,
// command and durable operation in the machine-cut run is the tested CLI.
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

#[test]
#[ignore = "creates one fresh private clustered-block validation seed"]
fn provision_machine_cut_seed() {
    let dir =
        PathBuf::from(std::env::var_os("TIDEFS_TEST_SEED_DIR").expect("private seed directory"));
    assert!(dir.is_absolute() && fs::read_dir(&dir).unwrap().next().is_none());
    let mib: u64 = std::env::var("TIDEFS_TEST_MEMBER_MIB")
        .unwrap()
        .parse()
        .unwrap();
    assert!((96..=2048).contains(&mib));
    let (pool, root) = make_seed(&dir.join("seed.img"), mib << 20);
    fs::write(dir.join("domain"), format!("{pool} {root}\n")).unwrap();
}
