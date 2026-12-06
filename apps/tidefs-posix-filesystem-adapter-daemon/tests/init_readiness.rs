// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use fuser::{Filesystem, KernelConfig, MountOption, Request};
use std::{
    fs,
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct PausedInit(mpsc::SyncSender<()>, mpsc::Receiver<()>);
impl Filesystem for PausedInit {
    fn init(&mut self, _: &Request<'_>, _: &mut KernelConfig) -> Result<(), i32> {
        self.0.send(()).map_err(|_| libc::EIO)?;
        self.1
            .recv_timeout(Duration::from_secs(8))
            .map_err(|_| libc::ETIMEDOUT)
    }
    fn lookup(&mut self, _: &Request<'_>, _: u64, _: &std::ffi::OsStr, reply: fuser::ReplyEntry) {
        // Distinguish a live kernel request from a readiness flag update.
        reply.error(libc::EREMOTEIO);
    }
}

// Match both our freshly allocated mountpoint and FSName before touching
// fusectl. Never choose a connection by scanning for the newest one.
fn connection(point: &Path) -> u32 {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap();
    let point = point
        .to_str()
        .unwrap()
        .replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012");
    let mut ids = mountinfo.lines().filter_map(|line| {
        let (fields, fs) = line.split_once(" - ")?;
        let mut f = fields.split_ascii_whitespace();
        let dev = f.nth(2)?;
        let mountpoint = f.nth(1)?;
        let mut kind = fs.split_ascii_whitespace();
        let ty = kind.next()?;
        (mountpoint == point
            && (ty == "fuse" || ty.starts_with("fuse."))
            && kind.next() == Some("tidefs-init-receipt-test"))
        .then(|| dev.strip_prefix("0:")?.parse().ok())
        .flatten()
    });
    let id = ids.next().expect("test FUSE mount not found");
    assert!(ids.next().is_none());
    id
}

#[test]
#[ignore = "requires Linux /dev/fuse, mounted fusectl and permission to abort this test's own connection"]
fn init_readiness_requires_a_full_device_reply() {
    for abort in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (entered, wait) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::channel();
        let se = fuser::spawn_mount2(
            PausedInit(entered, gate),
            dir.path(),
            &[MountOption::FSName("tidefs-init-receipt-test".into())],
        )
        .unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!se.wait_until_initialized(Duration::ZERO).unwrap());
        if abort {
            let id = connection(dir.path());
            fs::write(format!("/sys/fs/fuse/connections/{id}/abort"), b"1").unwrap();
        }
        release.send(()).unwrap();
        if abort {
            let end = Instant::now() + Duration::from_secs(5);
            while !se.guard.is_finished() && Instant::now() < end {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(
                se.guard.is_finished(),
                "failed INIT reply did not stop the session"
            );
            assert!(
                !se.wait_until_initialized(Duration::ZERO).unwrap(),
                "reported ready after aborting the INIT reply"
            );
            assert!(
                se.guard.join().unwrap().is_err(),
                "lost reply must not be a clean session exit"
            );
        } else {
            assert!(se.wait_until_initialized(Duration::from_secs(5)).unwrap());
            assert_eq!(
                fs::metadata(dir.path().join("probe"))
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EREMOTEIO)
            );
            se.join();
        }
    }
}
