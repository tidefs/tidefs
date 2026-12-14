// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_local_object_store::pool::foreground_write_service_probe::Codec;

const WARMUP: usize = 8;
const SAMPLES: usize = 64;

#[derive(Clone, Copy)]
pub(in crate::fuse_vfs_adapter::foreground_write_probe) enum Input {
    Compressible,
    Dense,
}

impl Input {
    pub(in crate::fuse_vfs_adapter::foreground_write_probe) fn current() -> Self {
        match std::env::var("TIDEFS_TEST_WRITE_TIMING_INPUT").as_deref() {
            Ok("compressible") => Self::Compressible,
            Ok("dense") => Self::Dense,
            _ => panic!("unknown write timing input"),
        }
    }

    pub(in crate::fuse_vfs_adapter::foreground_write_probe) fn write_sample(self, bytes: &mut [u8], iteration: usize) {
        match self {
            Self::Compressible => bytes.fill(1 + iteration as u8),
            Self::Dense => {
                // Deterministic varied payloads; do not time the generator.
                let mut seed = 0x9835_148d_652a_4c1e_u64.wrapping_mul(1 + iteration as u64);
                for word in bytes.chunks_exact_mut(8) {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    word.copy_from_slice(&seed.to_le_bytes());
                }
            }
        }
    }

    pub(in crate::fuse_vfs_adapter::foreground_write_probe) fn name(self) -> &'static str {
        match self {
            Self::Compressible => "compressible",
            Self::Dense => "dense",
        }
    }
}

#[test]
#[ignore = "exec entry point for matched mounted write timing"]
fn timed_write_provider() {
    let root = sandbox();
    let hold = |_: &[u8]| {
        Err(io::Error::other(
            "timing request must not hold service capacity",
        ))
    };
    match std::env::var("TIDEFS_TEST_WRITE_TIMING_ARM").as_deref() {
        Ok("session") => serve_write_sessions(&root.join("writer"), 1, hold, encode_body),
        Ok("shared") => serve_writes(&root.join("writer"), WARMUP + SAMPLES, hold, encode_body),
        _ => panic!("unknown write timing service"),
    }
    .unwrap();
}

#[test]
#[ignore = "exec entry point for matched mounted write timing"]
fn timed_write_mount() {
    let root = sandbox();
    let arm = std::env::var("TIDEFS_TEST_WRITE_TIMING_ARM").unwrap();
    assert!(matches!(arm.as_str(), "ordinary" | "shared" | "session"));
    let input = Input::current();
    let member = root.join("member.img");
    File::create_new(&member)
        .unwrap()
        .set_len(512 << 20)
        .unwrap();
    let devices = std::slice::from_ref(&member);
    let options = StoreOptions::default();
    let auth = RootAuthenticationKey::demo_key();
    let mut fs =
        LocalFileSystem::open_with_block_devices(&root, devices, options.clone(), auth).unwrap();
    fs.prepare_native_checkpoint_probe();
    let inode = fs.create_file("/selected", 0o640).unwrap().inode_id;
    let tail = vec![0xec; WRITE_BYTES];
    fs.write_file(
        "/selected",
        0,
        &[vec![0xdb; WRITE_BYTES], tail.clone()].concat(),
    )
    .unwrap();
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    let mut engine = VfsLocalFileSystem::new(fs);
    engine
        .set_timestamp_policy(tidefs_inode_attributes::timestamp::TimestampPolicy::Noatime)
        .unwrap();
    let mut owner = engine.shared_pool_owner();
    owner.enable_shared_write_zstd().unwrap();
    let tracker = owner.borrow().clone_writeback_range_tracker().unwrap();
    let mut adapter = FuseVfsAdapter::new(Box::new(engine))
        .unwrap()
        .with_writeback_cache_disabled()
        .with_writeback_range_tracker(tracker)
        .with_coherency_profile(crate::coherency_profile::CoherencyProfile::Strict)
        .with_timestamp_policy(TimestampPolicy::NoAtime);
    if arm != "ordinary" {
        adapter.foreground_write_probe = Some(Probe {
            owner,
            inode,
            lane: lane(&root, arm == "session"),
            next_mode: WriteProbe::Run,
            submitted: None,
            cut: MaterializationCut::None,
            quarantined: false,
            pending: None,
        });
    }
    let mount = root.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let mut session = fuser::Session::new(
        adapter,
        &mount,
        &[fuser::MountOption::FSName(format!(
            "tidefs-write-timing-{arm}"
        ))],
    )
    .unwrap();
    session.enable_test_io_interrupts();
    let session = session.spawn().unwrap();
    assert!(session.wait_until_initialized(WAIT).unwrap());
    let writer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(mount.join("selected"))
        .unwrap();
    let mut bytes = vec![0; WRITE_BYTES];
    let mut rows = Vec::with_capacity(SAMPLES);
    for i in 0..WARMUP + SAMPLES {
        input.write_sample(&mut bytes, i);
        let start = Instant::now();
        let n = writer.write_at(&bytes, 0).unwrap();
        let buffered = Instant::now();
        assert_eq!(n, WRITE_BYTES);
        writer.sync_all().unwrap();
        let selected = Instant::now();
        if i >= WARMUP {
            rows.push((
                (buffered - start).as_nanos(),
                (selected - buffered).as_nanos(),
            ));
        }
    }
    // Check the final selected frame before close, then check repair-mode
    // recovery after the owner has gone. Neither check is in the timer.
    let final_encoding = encode_body(
        Codec {
            algorithm: 1,
            level: 3,
            min_savings: 32,
        },
        &bytes,
    )
    .unwrap();
    assert_eq!(
        u16::from_le_bytes(final_encoding[..2].try_into().unwrap()),
        match input {
            Input::Compressible => 1,
            Input::Dense => 0,
        }
    );
    let check = |policy| {
        let imported = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &root,
            devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            options.clone(),
            auth,
            policy,
        )
        .unwrap();
        assert_eq!(
            imported.read_file("/selected").unwrap(),
            [&bytes[..], &tail[..]].concat()
        );
        assert_eq!(
            imported.first_stored_body(inode).unwrap(),
            &final_encoding[2..]
        );
    };
    check(RecoveryPolicy::ReadOnly);
    drop(writer);
    session.join().unwrap();
    check(RecoveryPolicy::RepairWriteback);
    eprintln!(
        "write timing {arm} {} {WRITE_BYTES} {}",
        input.name(),
        final_encoding.len() - 2
    );
    for (pwrite, fsync) in rows {
        eprintln!("write sample {pwrite} {fsync}");
    }
}
