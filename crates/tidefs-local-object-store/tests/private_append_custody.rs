// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass as IoClass, DeviceKind, ObjectKey,
    Pool, PoolConfig, PoolProperties, StoreError, StoreOptions,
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
#[ignore = "requires root and TIDEFS_QA_APPEND_PROBE built by instrument-append-provider.py"]
fn private_append_custody() {
    let probe = std::env::var_os("TIDEFS_QA_APPEND_PROBE").expect("instrumented write worker");
    assert_eq!(rustix::process::geteuid().as_raw(), 0);
    for (kill, corrupt) in [(false, false), (true, false), (false, true)] {
        let scratch = tempfile::tempdir().unwrap();
        let image = scratch.path().join("member");
        File::create(&image).unwrap().set_len(64 << 20).unwrap();
        let config = PoolConfig {
            name: "private-append".into(),
            root_path: scratch.path().join("metadata"),
            devices: vec![DeviceConfig {
                path: image.clone(), backing: DeviceBacking::RegularFileDev,
                class: DeviceClass::Data, kind: DeviceKind::Block { path: image.clone() },
                media_class: Default::default(), encryption: None, compression: None,
            }],
        };
        let options = StoreOptions::default();
        let properties = PoolProperties::default();
        let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
        let root = Pool::canonical_root_key();
        let key = ObjectKey::from_name(b"private immutable dependency");
        let guard = ObjectKey::from_name(b"unrelated guard");
        pool.put(IoClass::Data, guard, b"guard bytes").unwrap();
        pool.put(IoClass::Data, root, b"selected predecessor").unwrap();
        pool.sync_all().unwrap();
        let old_root = pool.raw_canonical_selection().expect("selected root");
        let before = pool.raw_member_next_records();
        let runtime = scratch.path().join("io");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let release = scratch.path().join("release");
        rustix::fs::mknodat(rustix::fs::CWD, &release, rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR, 0).unwrap();
        let held = scratch.path().join("held");
        let mut gate = OpenOptions::new().read(true).write(true).open(&release).unwrap();
        let mut worker = Worker(Command::new(&probe).arg(&runtime).arg("1")
            .env("QA_APPEND_A", &image).env("QA_APPEND_HELD", &held).env("QA_APPEND_RELEASE", &release)
            .spawn().unwrap());
        await_condition(|| Path::new(&runtime).join("append-write").exists());
        let claim = Arc::new(File::create(scratch.path().join("claim")).unwrap());
        pool.enable_hosted_batch_writer(runtime, &claim).unwrap();
        let data = vec![0x79; 64 << 10];
        let pending = pool.post_private_data_append(key, &data).unwrap().expect("eligible prefix");
        await_condition(|| held.exists());
        let Err(mut pending) = pool.collect_private_data_append(pending).unwrap() else {
            panic!("a still-held write returned completion");
        };
        assert_eq!(pool.raw_member_next_records(), before);
        assert_eq!(pool.raw_canonical_selection(), Some(old_root));
        assert_eq!(pool.get(IoClass::Data, key).unwrap(), None);
        assert_eq!(pool.get(IoClass::Data, guard).unwrap().as_deref(), Some(b"guard bytes".as_slice()));
        assert!(!pool.mutation_requires_reopen());
        assert!(matches!(pool.put(IoClass::Data, key, b"conflict"),
            Err(StoreError::Io { source, .. }) if source.kind() == io::ErrorKind::WouldBlock));
        if kill || corrupt {
            if kill {
                worker.0.kill().unwrap();
                worker.0.wait().unwrap();
            } else {
                let offset = std::fs::read_to_string(&held).unwrap().parse::<u64>().unwrap();
                gate.write_all(b"g").unwrap();
                let fd = pending.readiness();
                let mut ready = [rustix::event::PollFd::from_borrowed_fd(fd, rustix::event::PollFlags::IN)];
                let limit = rustix::event::Timespec { tv_sec: 5, tv_nsec: 0 };
                assert_eq!(rustix::event::poll(&mut ready, Some(&limit)).unwrap(), 1);
                assert!(ready[0].revents().contains(rustix::event::PollFlags::IN));
                assert!(worker.0.try_wait().unwrap().is_none());
                let member = OpenOptions::new().read(true).write(true).open(&image).unwrap();
                // The worker has closed the range after writing it. Flip an
                // exact payload byte before the owner can verify the prefix.
                let at = offset + 4096;
                let mut byte = [0];
                member.read_exact_at(&mut byte, at).unwrap();
                assert_eq!(byte, [0x79]);
                member.write_all_at(&[byte[0] ^ 1], at).unwrap();
            }
            let error = match pool.collect_private_data_append(pending) {
                Err(error) => error,
                Ok(_) => panic!("a broken transfer authorized an install"),
            };
            if corrupt {
                assert!(matches!(error, StoreError::ChecksumMismatch { .. }), "{error}");
            }
            assert!(pool.mutation_requires_reopen());
            assert!(pool.sync_all().is_err());
            assert_eq!(pool.get(IoClass::Data, key).unwrap(), None);
            assert_eq!(pool.raw_member_next_records(), before);
        } else {
            gate.write_all(b"g").unwrap();
            let deadline = Instant::now() + Duration::from_secs(8);
            let receipt = loop {
                match pool.collect_private_data_append(pending).unwrap() {
                    Ok(receipt) => break receipt,
                    Err(waiting) => pending = waiting,
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(pool.get_with_current_receipt(IoClass::Data, key).unwrap(), Some((data.clone(), receipt)));
            let mut successor = before;
            *successor.values_mut().next().unwrap() += 2;
            assert_eq!(pool.raw_member_next_records(), successor);
            assert_eq!(pool.raw_canonical_selection(), Some(old_root));
        }
        drop(pool);
        if corrupt {
            // This row is an in-process readback rejection test. The on-disk
            // tail is intentionally damaged and isn't a clean reopen input.
            continue;
        }
        let reader = Pool::open_read_only_existing(config, properties, &options).unwrap();
        assert_eq!(reader.get(IoClass::Data, root).unwrap().as_deref(), Some(b"selected predecessor".as_slice()));
        assert_eq!(reader.get(IoClass::Data, key).unwrap(), if kill { None } else { Some(data) });
    }
}
