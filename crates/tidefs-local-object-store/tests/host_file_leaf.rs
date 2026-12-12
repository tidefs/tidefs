// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    Pool, PoolConfig, PoolProperties, StoreOptions,
};

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn await_condition(mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !f() {
        assert!(Instant::now() < deadline, "worker rendezvous timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires root and TIDEFS_QA_READ_PROBE built by instrument-read-provider.py"]
fn host_file_leaf() {
    let probe = std::env::var_os("TIDEFS_QA_READ_PROBE").expect("instrumented read worker");
    assert_eq!(rustix::process::geteuid().as_raw(), 0);
    for corrupt in [false, true] {
        let scratch = tempfile::tempdir().unwrap();
        let image = scratch.path().join("member");
        File::create(&image).unwrap().set_len(64 << 20).unwrap();
        let config = PoolConfig {
            name: "host-file-leaf".into(),
            root_path: scratch.path().join("metadata"),
            devices: vec![DeviceConfig {
                path: image.clone(), backing: DeviceBacking::RegularFileDev,
                class: DeviceClass::Data, kind: DeviceKind::Block { path: image.clone() },
                media_class: Default::default(), encryption: None, compression: None,
            }],
        };
        let mut pool = Pool::create(config, PoolProperties::default(), &StoreOptions::default()).unwrap();
        let key = ObjectKey::from_name(b"file data leaf");
        let payload = vec![0x79; 128 << 10];
        let receipt = pool.put_with_receipt(IoClass::Data, key, &payload).unwrap().1;
        pool.sync_all().unwrap();
        let runtime = scratch.path().join("io");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let release = scratch.path().join("release");
        rustix::fs::mknodat(rustix::fs::CWD, &release, rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR, 0).unwrap();
        let held = scratch.path().join("held");
        let mut gate = OpenOptions::new().read(true).write(true).open(&release).unwrap();
        let _worker = Worker(Command::new(&probe).arg(&runtime).arg("1")
            .env("QA_READ_MEMBER", &image).env("QA_READ_HELD", &held).env("QA_READ_RELEASE", &release)
            .spawn().unwrap());
        await_condition(|| runtime.join("manifest-read").exists());
        let claim = File::create(scratch.path().join("claim")).unwrap();
        let captured = [(key, receipt.generation, payload.len() as u64)];
        let plan = pool.prepare_member_reads(&captured).unwrap().unwrap();
        let mut pending = plan.post_single_file(&runtime, &claim).unwrap().unwrap();
        await_condition(|| std::fs::read_to_string(&held).is_ok_and(|s| !s.is_empty()));
        assert!(pending.poll().unwrap().is_none());
        assert!(pool.prepare_member_reads(&captured).unwrap().is_none());
        if corrupt {
            let offset = std::fs::read_to_string(held).unwrap().parse::<u64>().unwrap() + 4096;
            let member = OpenOptions::new().read(true).write(true).open(&image).unwrap();
            let mut byte = [0];
            member.read_exact_at(&mut byte, offset).unwrap();
            assert_eq!(byte, [0x79]);
            member.write_all_at(&[byte[0] ^ 1], offset).unwrap();
        }
        gate.write_all(b"g").unwrap();
        let fd = pending.readiness();
        let mut ready = [rustix::event::PollFd::from_borrowed_fd(fd, rustix::event::PollFlags::IN)];
        let limit = rustix::event::Timespec { tv_sec: 5, tv_nsec: 0 };
        assert_eq!(rustix::event::poll(&mut ready, Some(&limit)).unwrap(), 1);
        assert!(ready[0].revents().contains(rustix::event::PollFlags::IN));
        if corrupt {
            assert!(pending.poll().is_err());
        } else {
            assert_eq!(pending.poll().unwrap(), Some(payload));
        }
        drop(pending);
        assert!(pool.prepare_member_reads(&captured).unwrap().is_some());
    }
}
