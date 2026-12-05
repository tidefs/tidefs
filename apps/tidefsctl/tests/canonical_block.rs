// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "block-volume"))]
use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::AsFd,
        unix::fs::{FileExt, FileTypeExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use tidefs_block_volume_adapter_ublk_control_runtime::{
    issue_get_dev_info2, TIDEFS_UBLK_FIXED_FEATURES,
};
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const VOL: DatasetId = DatasetId([4; 16]);
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn attach(member: &Path, floor: u64) -> (Server, File, PathBuf) {
    let child = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "block",
            "attach",
            &format!("{}/{}", "07".repeat(16), "04".repeat(16)),
            "--canonical-member",
            &"08".repeat(16),
            "--minimum-generation",
            &floor.to_string(),
            "--queue-depth",
            "8",
            "--devices",
        ])
        .arg(member)
        .spawn()
        .unwrap();
    let mut server = Server(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    let control = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ublk-control")
        .unwrap();
    let mut observation = String::new();
    loop {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "block server exited before ready"
        );
        assert!(
            Instant::now() < deadline,
            "block server readiness timeout: {observation}"
        );
        for e in fs::read_dir("/sys/class/block").unwrap() {
            let e = e.unwrap();
            let name = e.file_name();
            let Some(n) = name
                .to_str()
                .and_then(|s| s.strip_prefix("ublkb"))
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let mut ours = || match issue_get_dev_info2(control.as_fd(), n) {
                Ok(i) => {
                    observation = format!(
                        "device {n}: PID {} expected {}, flags {:#x}",
                        i.ublksrv_pid,
                        server.0.id(),
                        i.flags
                    );
                    i.dev_id==n && i.ublksrv_pid==server.0.id() as i32 && i.flags & TIDEFS_UBLK_FIXED_FEATURES.bits()==TIDEFS_UBLK_FIXED_FEATURES.bits() && i.flags & (tidefs_block_volume_adapter_ublk_control_runtime::TIDEFS_UBLK_ADD_DEV_REQUIRED_FEATURES.bits() & !TIDEFS_UBLK_FIXED_FEATURES.bits())==0
                }
                Err(e) => {
                    observation = format!("GET_DEV_INFO2 {n}: {e:?}");
                    false
                }
            };
            if !ours() {
                continue;
            }
            let dev = match OpenOptions::new()
                .read(true)
                .write(true)
                .open(Path::new("/dev").join(name))
            {
                Ok(f) => f,
                Err(e) if matches!(e.raw_os_error(), Some(2 | 6 | 19)) => continue,
                Err(e) => panic!("open owned ublk device: {e}"),
            };
            assert!(dev.metadata().unwrap().file_type().is_block_device() && ours());
            return (server, dev, e.path());
        }
        thread::sleep(Duration::from_millis(20));
    }
}
fn flushes(sys: &Path) -> u64 {
    fs::read_to_string(sys.join("stat"))
        .unwrap()
        .split_whitespace()
        .nth(15)
        .unwrap()
        .parse()
        .unwrap()
}
#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk, io_uring and admitted local TMPDIR"]
fn acknowledged_block_write_survives_server_kill_and_fresh_attach() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(
        !fs::read_dir("/sys/class/block").unwrap().any(|e| e
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"ublkb")),
        "use a guest with no existing ublk exports"
    );
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    let baseline = p.create_volume(VOL, 128 * 1024).unwrap();
    drop(p);
    let (mut srv, dev, sys) = attach(&member, baseline.generation.get());
    assert_eq!(
        fs::read_to_string(sys.join("queue/logical_block_size"))
            .unwrap()
            .trim(),
        "4096"
    );
    assert_eq!(fs::read_to_string(sys.join("size")).unwrap().trim(), "256");
    assert_eq!(
        fs::read_to_string(sys.join("queue/max_hw_sectors_kb"))
            .unwrap()
            .trim(),
        "128"
    );
    let off = 3 * 4096;
    let mut expected = [0; 8192];
    for (i, b) in expected.iter_mut().enumerate() {
        *b = (i % 239) as u8;
    }
    let prev = flushes(&sys);
    dev.write_all_at(&expected, off).unwrap();
    dev.sync_all().unwrap();
    assert!(
        flushes(&sys) > prev,
        "sync did not complete a Linux block flush"
    );
    srv.0.kill().unwrap();
    assert!(!srv.0.wait().unwrap().success());
    drop(dev);
    drop(srv);
    let root = tidefs_local_member::MemberReader::open(&member, ID)
        .unwrap()
        .recover_root(baseline.generation.get() + 2)
        .unwrap()
        .stamp;
    let (mut srv, dev, _) = attach(&member, root.generation.get());
    let mut observed = [0; 8192];
    dev.read_exact_at(&mut observed, off).unwrap();
    assert_eq!(observed, expected);
    let mut hole = [1; 4096];
    dev.read_exact_at(&mut hole, 0).unwrap();
    assert_eq!(hole, [0; 4096]);
    drop(dev);
    let pid = srv.0.id().to_string();
    assert!(Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(s) = srv.0.try_wait().unwrap() {
            assert!(s.success(), "unclean ublk shutdown: {s}");
            break;
        }
        assert!(Instant::now() < end, "shutdown timeout");
        thread::sleep(Duration::from_millis(20));
    }
}
