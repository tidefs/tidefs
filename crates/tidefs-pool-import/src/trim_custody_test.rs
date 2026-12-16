// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{pool_import_owned_for_fixed_roster, tests::write_test_label, ImportError};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const POOL: [u8; 16] = [0xaa; 16];
const OFFSET: u64 = 32 << 20;
const SIZE: usize = 64 << 10;
const TEST: &str = "trim_custody_test::discard_import_custody";

fn child(role: &str, dir: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--ignored", "--exact", TEST, "--nocapture"]);
    command.env("TIDEFS_TRIM_TEST_ROLE", role).env("TIDEFS_TRIM_TEST_DIR", dir);
    command
}

fn byte(stream: &mut UnixStream) -> u8 {
    let mut b = [0];
    stream.read_exact(&mut b).unwrap();
    b[0]
}

#[test]
#[ignore = "requires an explicitly provisioned disposable Linux loop member"]
fn discard_import_custody() {
    let member = PathBuf::from(std::env::var_os("TIDEFS_TEST_TRIM_LOOP").unwrap());
    assert_eq!(member.parent(), Some(Path::new("/dev")));
    let unit = member.file_name().unwrap().to_str().unwrap().strip_prefix("loop").unwrap();
    assert!(unit.parse::<u32>().is_ok() && member.symlink_metadata().unwrap().file_type().is_block_device());
    let backing = std::fs::read_to_string(format!("/sys/class/block/loop{unit}/loop/backing_file")).unwrap();
    let scratch = PathBuf::from(std::env::var_os("TIDEFS_TEST_TRIM_SCRATCH").unwrap());
    let backing = Path::new(backing.trim_end());
    assert_eq!(backing, scratch.join("disposable-trim-member"));
    let blocks = || backing.metadata().unwrap().blocks();
    let open = || OpenOptions::new().read(true).write(true).open(&member).unwrap();
    let role = std::env::var("TIDEFS_TRIM_TEST_ROLE").ok();
    if let Some(role) = role.as_deref() {
        let dir = PathBuf::from(std::env::var_os("TIDEFS_TRIM_TEST_DIR").unwrap());
        if role == "worker" {
            let disk = open();
            let mut gate = UnixStream::connect(dir.join("gate")).unwrap();
            gate.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
            gate.write_all(b"R").unwrap();
            if byte(&mut gate) == b'D' {
                assert!(Command::new("blkdiscard").args([
                    "--offset", &OFFSET.to_string(), "--length", &SIZE.to_string(),
                ]).arg(&member).status().unwrap().success());
                disk.sync_all().unwrap();
            }
            gate.write_all(b"S").unwrap();
            // EOF at the controller means this process closed the request.
            return;
        }
        assert!(matches!(role, "guarded" | "unguarded"));
        let import = pool_import_owned_for_fixed_roster(std::slice::from_ref(&member), &dir, POOL).unwrap();
        let custody = if role == "guarded" {
            Stdio::from(import.retain_member_io().unwrap())
        } else {
            Stdio::null()
        };
        assert!(child("worker", &dir).stdin(custody).spawn().unwrap().wait().unwrap().success());
        return;
    }

    let disk = open();
    for (role, guarded) in [("unguarded", false), ("guarded", true)] {
        write_test_label(&mut open(), "trim_custody");
        let before = vec![0x5a; 3 * SIZE];
        let base = OFFSET - SIZE as u64;
        disk.write_all_at(&before, base).unwrap();
        disk.sync_all().unwrap();
        let blocks_before = blocks();
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("gate")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut owner = child(role, dir.path()).stdin(Stdio::null()).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut gate = loop {
            match listener.accept() {
                Ok((gate, _)) => break gate,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    let _ = owner.kill();
                    let _ = owner.wait();
                    panic!("discard worker never connected: {e}");
                }
            }
        };
        gate.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        assert_eq!(byte(&mut gate), b'R');
        owner.kill().unwrap();
        assert!(!owner.wait().unwrap().success());
        let import = || pool_import_owned_for_fixed_roster(std::slice::from_ref(&member), dir.path(), POOL);
        let try_import = import();
        if guarded {
            assert!(matches!(try_import, Err(ImportError::MemberIoInFlight { pool_uuid: POOL })));
        } else {
            try_import.unwrap().export().unwrap();
        }
        let mut after = vec![0; before.len()];
        disk.read_exact_at(&mut after, base).unwrap();
        assert_eq!(after, before);
        // Never submit discard in the unguarded control after takeover.
        gate.write_all(if guarded { b"D" } else { b"A" }).unwrap();
        assert_eq!(byte(&mut gate), b'S');
        assert_eq!(gate.read(&mut [0]).unwrap(), 0);
        let deadline = Instant::now() + Duration::from_secs(8);
        let successor = loop {
            match import() {
                Ok(owner) => break owner,
                Err(ImportError::MemberIoInFlight { .. }) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("replacement writer refused after terminal discard: {e}"),
            }
        };
        disk.read_exact_at(&mut after, base).unwrap();
        let mut want = before;
        if guarded {
            want[SIZE..2 * SIZE].fill(0);
        }
        assert_eq!(after, want);
        let released = blocks_before.checked_sub(blocks()).unwrap();
        assert_eq!(released, if guarded { SIZE as u64 / 512 } else { 0 });
        successor.export().unwrap();
        eprintln!("TRIM-CUSTODY {role}: exact bytes, {released} released 512-byte blocks, successor admitted");
    }
}
