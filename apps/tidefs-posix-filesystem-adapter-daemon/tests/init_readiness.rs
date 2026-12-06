// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use fuser::{Filesystem, KernelConfig, MountOption, Request};
use std::{fs, path::Path, sync::mpsc, thread, time::Duration};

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
fn abort_connection(point: &Path) {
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
    let id: u32 = ids.next().expect("test FUSE mount not found");
    assert!(ids.next().is_none());
    fs::write(format!("/sys/fs/fuse/connections/{id}/abort"), b"1").unwrap();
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
            abort_connection(dir.path());
            // A long wait must be interrupted by the exit, not merely return
            // the right error after its deadline. Late callers also see it.
            let errors = thread::scope(|scope| {
                let (begun, starting) = mpsc::channel();
                let (done, outcome) = mpsc::channel();
                for _ in 0..2 {
                    let (session, begun, done) = (&se, begun.clone(), done.clone());
                    scope.spawn(move || {
                        begun.send(()).unwrap();
                        done.send(session.wait_until_initialized(Duration::from_secs(12)))
                            .unwrap();
                    });
                }
                starting.recv().unwrap();
                starting.recv().unwrap();
                release.send(()).unwrap();
                [(); 2].map(|()| {
                    outcome
                        .recv_timeout(Duration::from_secs(4))
                        .expect("exit did not wake both waiters")
                        .expect_err("dead INIT worker was reported as ready or timed out")
                })
            });
            let late_error = se.wait_until_initialized(Duration::ZERO).unwrap_err();
            let worker_error = se.guard.join().unwrap().unwrap_err();
            assert!(worker_error.raw_os_error().is_some());
            for error in errors {
                assert_eq!(error.raw_os_error(), worker_error.raw_os_error());
            }
            assert_eq!(late_error.raw_os_error(), worker_error.raw_os_error());
        } else {
            release.send(()).unwrap();
            assert!(se.wait_until_initialized(Duration::from_secs(5)).unwrap());
            assert_eq!(
                fs::metadata(dir.path().join("probe"))
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EREMOTEIO)
            );
            // The mount is gone, but a completed INIT is still an observed fact.
            abort_connection(dir.path());
            let start = std::time::Instant::now();
            while !se.guard.is_finished() {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "session did not exit after abort"
                );
                thread::sleep(Duration::from_millis(10));
            }
            assert!(se.wait_until_initialized(Duration::ZERO).unwrap());
            se.join();
        }
    }
}

#[test]
#[ignore = "requires Linux /dev/fuse, mounted fusectl and permission to abort this test's own connection"]
fn clean_session_end_before_init_is_not_a_timeout() {
    struct NoInit;
    impl Filesystem for NoInit {
        fn init(&mut self, _: &Request<'_>, _: &mut KernelConfig) -> Result<(), i32> {
            panic!("aborted connection unexpectedly dispatched INIT")
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let se = fuser::Session::new(
        NoInit,
        dir.path(),
        &[MountOption::FSName("tidefs-init-receipt-test".into())],
    )
    .unwrap();
    // The device is mounted, but nobody has read INIT. The real device read
    // after an abort returns ENODEV and the normal run loop ends cleanly.
    abort_connection(dir.path());
    let se = se.spawn().unwrap();
    assert_eq!(
        se.wait_until_initialized(Duration::from_secs(5))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    se.guard.join().unwrap().unwrap();
}
