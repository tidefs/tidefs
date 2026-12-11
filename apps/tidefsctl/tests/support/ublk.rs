// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Drive the isolated Linux ublk fixture. Never open a device by index alone.
use std::{
    fs::{self, File, OpenOptions},
    os::{fd::AsFd, unix::fs::FileTypeExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use tidefs_block_volume_adapter_ublk_control_runtime::{
    issue_get_dev_info2, TIDEFS_UBLK_FIXED_FEATURES,
};
use tidefs_canonical_frame::DatasetId;
pub(super) struct Server(pub(super) Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub(super) fn export_command(
    member: &Path,
    id: DatasetId,
    floor: u64,
    limit: Option<u64>,
) -> Command {
    let cli = env!("CARGO_BIN_EXE_tidefsctl");
    let mut cmd = if let Some(limit) = limit {
        let mut cmd = Command::new("prlimit");
        cmd.arg(format!("--fsize={limit}:{limit}"))
            .arg("--")
            .arg(cli);
        cmd
    } else {
        Command::new(cli)
    };
    cmd.args([
        "block",
        "attach",
        &format!("{}/{:032x}", "07".repeat(16), u128::from_be_bytes(id.0)),
        "--canonical-member",
        &"08".repeat(16),
        "--minimum-generation",
        &floor.to_string(),
        "--queue-depth",
        "8",
        "--devices",
    ])
    .arg(member);
    cmd
}
pub(super) fn expect_refused(mut cmd: Command, why: &str) {
    use std::{io::Read, process::Stdio};
    // Other deliberately killed test servers can leave entries during kernel
    // teardown. A refused attach must not leave a new device in this guest.
    let exports = || {
        fs::read_dir("/sys/class/block")
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.as_encoded_bytes().starts_with(b"ublkb"))
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before_devices = exports();
    let mut server = Server(cmd.stderr(Stdio::piped()).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "refused block attach did not exit"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let mut err = String::new();
    server
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert!(
        exports().is_subset(&before_devices),
        "refused export added a block device"
    );
    assert!(err.contains(why), "expected {why}: {err}");
}
pub(super) fn wait_for_export(server: Server) -> (Server, File, PathBuf) {
    wait_for_device(server, true)
}
pub(super) fn wait_for_device(mut server: Server, writable: bool) -> (Server, File, PathBuf) {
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
                .write(writable)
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
pub(super) fn offline_status(member: &Path, floor: u64) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "pool",
            "status",
            &"07".repeat(16),
            "--canonical-member",
            &"08".repeat(16),
            "--minimum-generation",
            &floor.to_string(),
            "--json",
            "--devices",
        ])
        .arg(member)
        .output()
        .unwrap()
}

pub(super) fn terminate_export(mut srv: Server) -> std::process::ExitStatus {
    let pid = srv.0.id().to_string();
    assert!(Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(s) = srv.0.try_wait().unwrap() {
            return s;
        }
        assert!(Instant::now() < end, "shutdown timeout");
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn stop_export(srv: Server) {
    let status = terminate_export(srv);
    assert!(status.success(), "unclean ublk shutdown: {status}");
}
