// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "block-volume"))]
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{fs::FileExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
#[path = "support/ublk.rs"]
mod ublk;
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
use ublk::{expect_refused, export_command, offline_status, stop_export, wait_for_device, Server};
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const VOL: DatasetId = DatasetId([4; 16]);
fn start_export(member: &Path, floor: u64, limit: Option<u64>) -> Server {
    Server(export_command(member, VOL, floor, limit).spawn().unwrap())
}
fn attach(member: &Path, floor: u64) -> (Server, File, PathBuf) {
    ublk::wait_for_export(start_export(member, floor, None))
}
#[path = "canonical_block/auxiliary_nvme.rs"]
mod auxiliary_nvme;
#[path = "canonical_block/replayable_power.rs"]
mod replayable_power;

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
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn read_only_device_serves_damaged_mirror_without_repair_or_takeover() {
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::ReadOnlyVolume;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64;
    let mut p = LocalPool::create_new(&member, ID, size).unwrap();
    let empty = p.create_volume(VOL, 16384).unwrap();
    let tip = p.write_volume(VOL, 4096, &[0x34; 4096]).unwrap();
    drop(p);
    let floor = tip.generation.get();
    let backup = size - LABEL_AREA_BYTES + (1 + floor % 2) * FRAME_BYTES as u64;
    let raw = OpenOptions::new().write(true).open(&member).unwrap();
    raw.write_all_at(&[0; FRAME_BYTES], backup).unwrap();
    raw.sync_all().unwrap();
    drop(raw);
    let damaged = fs::read(&member).unwrap();
    let command = |g, digest| {
        let mut c = export_command(&member, VOL, g, None);
        c.args([
            "--read-only",
            "--expected-root-digest",
            blake3::Hash::from_bytes(digest).to_hex().as_str(),
        ]);
        c
    };
    expect_refused(command(floor, empty.digest), "RootDigestMismatch");
    expect_refused(command(floor + 1, tip.digest), "RootBelowFloor");
    // Open a second reader first: no momentary promotion to writer on attach.
    let peer = ReadOnlyVolume::open(&member, ID, VOL, floor).unwrap();
    let (server, dev, sys) =
        ublk::wait_for_device(Server(command(floor, tip.digest).spawn().unwrap()), false);
    assert_eq!(fs::read_to_string(sys.join("ro")).unwrap().trim(), "1");
    assert_eq!(fs::read_to_string(sys.join("size")).unwrap().trim(), "32");
    assert_eq!(
        fs::read_to_string(sys.join("queue/write_zeroes_max_bytes"))
            .unwrap()
            .trim(),
        "0"
    );
    let mut bytes = [0xff; 16384];
    dev.read_exact_at(&mut bytes, 0).unwrap();
    let mut expected = [0; 16384];
    expected[4096..8192].fill(0x34);
    assert!(bytes == expected);
    drop(peer);
    expect_refused(export_command(&member, VOL, floor, None), "MemberBusy");
    let path = Path::new("/dev").join(sys.file_name().unwrap());
    // Depending on kernel policy the refusal can be at open or at write.
    let err = OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.write_at(&[0x76; 4096], 4096))
        .unwrap_err();
    assert!(
        matches!(
            err.raw_os_error(),
            Some(libc::EROFS | libc::EACCES | libc::EPERM)
        ),
        "write to read-only device: {err}"
    );
    drop(dev);
    stop_export(server);
    assert!(
        fs::read(&member).unwrap() == damaged,
        "read-only attach changed damaged member"
    );
    assert_eq!(
        ReadOnlyVolume::open(&member, ID, VOL, floor)
            .unwrap()
            .stamp(),
        tip
    );
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk, io_uring, prlimit and admitted local TMPDIR"]
fn acknowledged_block_write_survives_server_loss_and_torn_takeover() {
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
    let busy = offline_status(&member, 0);
    assert!(
        !busy.status.success()
            && busy.stdout.is_empty()
            && String::from_utf8_lossy(&busy.stderr).contains("MemberBusy")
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
    let healthy = dir.path().join("healthy-control");
    fs::copy(&member, &healthy).unwrap();
    interrupt_takeover(&healthy, root, false);
    interrupt_takeover(&member, root, true);
    let (srv, dev, _) = attach(&member, root.generation.get());
    let mut observed = [0; 8192];
    dev.read_exact_at(&mut observed, off).unwrap();
    assert_eq!(observed, expected);
    let mut hole = [1; 4096];
    dev.read_exact_at(&mut hole, 0).unwrap();
    assert_eq!(hole, [0; 4096]);
    drop(dev);
    stop_export(srv);
}

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn canonical_direct_writes_use_the_existing_request_limit() {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    use tidefs_local_member::ReadOnlyVolume;

    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    const BLOCK: usize = 4096;
    const LIMIT: usize = 128 * 1024;
    #[repr(align(4096))]
    struct Payload([u8; LIMIT + BLOCK]);

    for (count, writes) in [(48 * 1024, 1), (LIMIT + BLOCK, 2)] {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let mut pool =
            LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 512 * 4096).unwrap();
        let created = pool.create_volume(VOL, (2 * LIMIT) as u64).unwrap();
        drop(pool);
        let (srv, buffered, sys) = attach(&member, created.generation.get());
        let disk = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_DIRECT | libc::O_NOFOLLOW)
            .open(Path::new("/dev").join(sys.file_name().unwrap()))
            .unwrap();
        let meta = disk.metadata().unwrap();
        assert!(meta.file_type().is_block_device());
        assert_eq!(meta.rdev(), buffered.metadata().unwrap().rdev());
        assert_eq!(
            fs::read_to_string(sys.join("queue/max_hw_sectors_kb"))
                .unwrap()
                .trim(),
            "128"
        );
        let mut input = Payload([0; LIMIT + BLOCK]);
        for (i, p) in input.0[..count].iter_mut().enumerate() {
            *p = (1 + i % 251) as u8;
        }
        let previous_flushes = flushes(&sys);
        assert_eq!(disk.write_at(&input.0[..count], 0).unwrap(), count);
        disk.sync_all().unwrap();
        assert!(flushes(&sys) > previous_flushes);
        drop(disk);
        drop(buffered);
        stop_export(srv);
        let reopened = ReadOnlyVolume::open(&member, ID, VOL, created.generation.get()).unwrap();
        for (i, expected) in input.0[..count].chunks_exact(BLOCK).enumerate() {
            assert_eq!(reopened.read((i * BLOCK) as u64, BLOCK).unwrap(), expected);
        }
        assert_eq!(
            reopened.stamp().generation.get(),
            created.generation.get() + 1 + writes,
            "one takeover and {writes} publications for a {count}-byte direct write"
        );
    }
}

// RLIMIT_FSIZE allows a prefix of one real pwrite. Linux kills the CLI on
// the following write; no timing race or publisher hook selects the cut.
fn cut_descriptor_write(member: &Path, g: u64, limit: usize) {
    let mut cut = start_export(member, g, Some(limit as u64));
    let end = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = cut.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < end, "recovery did not hit file-size cut");
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        status.signal(),
        Some(25),
        "expected Linux SIGXFSZ during descriptor write, got {status}"
    );
}

fn interrupt_takeover(member: &Path, root: tidefs_local_member::RootStamp, damage_primary: bool) {
    const SECTOR: usize = 4096;
    const PART: usize = 88; // cuts midway through the new parent digest
    let before = fs::read(member).unwrap();
    let g = root.generation.get();
    let slot = |generation: u64| SECTOR * (1 + (generation % 2) as usize);
    let pos = before.len() - LABEL_AREA_BYTES as usize + slot(g + 1);
    if damage_primary {
        let disk = OpenOptions::new().write(true).open(member).unwrap();
        let primary = slot(g - 1);
        assert_eq!(
            &before[primary..primary + SECTOR],
            &before[pos..pos + SECTOR]
        );
        // Damage a byte on each side of the repair cut. Seeing only the first
        // restored distinguishes a torn primary repair from a skipped one.
        let last = primary + SECTOR - 1;
        disk.write_all_at(&[before[primary] ^ 1], primary as u64)
            .unwrap();
        disk.write_all_at(&[before[last] ^ 1], last as u64).unwrap();
        disk.sync_all().unwrap();
        drop(disk);
        cut_descriptor_write(member, g, primary + PART);
        let mut partial = before.clone();
        partial[last] ^= 1;
        assert!(
            fs::read(member).unwrap() == partial,
            "repair must not write the sole backup"
        );
        let status = offline_status(member, g);
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        assert_eq!(report["generation"], g);
        assert_eq!(
            report["root_digest"],
            blake3::Hash::from_bytes(root.digest).to_hex().as_str()
        );
        let pair = &report["root_slots"][((g - 1) % 2) as usize];
        assert_eq!(pair["primary"]["state"], "damaged");
        assert_eq!(pair["backup"]["generation"], g - 1);
    }
    // An uncontended clean takeover keeps the tree refs; build its expected
    // prefix from the previous tip and the specified format-1 successor fields.
    let mut prefix = before[slot(g)..slot(g) + PART].to_vec();
    assert_eq!(&prefix[..8], b"TIDEROOT");
    prefix[56..64].copy_from_slice(&(g + 1).to_le_bytes());
    prefix[64..72].copy_from_slice(&g.to_le_bytes());
    prefix[72..PART].copy_from_slice(&root.digest[..PART - 72]);
    cut_descriptor_write(member, g, pos + PART);
    let after = fs::read(member).unwrap();
    let mut expected = before;
    assert_ne!(&expected[pos..pos + PART], prefix.as_slice());
    expected[pos..pos + PART].copy_from_slice(&prefix);
    let report = offline_status(member, g);
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    assert!(
        after == expected,
        "expected the intact predecessor primary and only a torn backup prefix"
    );
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    let torn = ((g + 1) % 2) as usize;
    let intact = (g % 2) as usize;
    assert_eq!(report["generation"], g);
    assert_eq!(
        report["root_digest"],
        blake3::Hash::from_bytes(root.digest).to_hex().as_str()
    );
    assert_eq!(report["root_copies_match"], false);
    assert_eq!(report["root_slots"][torn]["primary"]["generation"], g - 1);
    assert_eq!(
        report["root_slots"][torn]["backup"],
        serde_json::json!({"state":"damaged"})
    );
    assert_eq!(report["root_slots"][intact]["primary"]["generation"], g);
    assert_eq!(report["root_slots"][intact]["backup"]["generation"], g);
    let refusal = offline_status(member, g + 1);
    assert!(!refusal.status.success() && refusal.stdout.is_empty());
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("RootBelowFloor"));
    assert!(
        fs::read(member).unwrap() == after,
        "offline status modified the interrupted image"
    );
    if !damage_primary {
        if let Some(path) = std::env::var_os("TIDEFS_TEST_CUT_IMAGE") {
            use std::io::Write;
            let mut image = File::create_new(path).unwrap();
            image.write_all(&after).unwrap();
            image.sync_all().unwrap();
        }
    }
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn flush_cannot_report_the_previous_receipt_after_retained_data_changes() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let other = DatasetId([11; 16]);
    let mut p = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    p.create_volume(VOL, 128 * 1024).unwrap();
    p.create_volume(other, 8192).unwrap();
    let marker = b"unrelated-but-retained-flush-data";
    let stamp = p.write_volume(other, 0, marker).unwrap();
    drop(p);
    // A pin selects the source, not the generation to report forever. Read each
    // event before device close or a new server can issue an additional flush.
    let log = t.path().join("barriers.log");
    let attach_logged = |floor, digest: &str| {
        let sink = File::create(&log).unwrap();
        let server = export_command(&path, VOL, floor, None)
            .args(["--expected-root-digest", digest])
            .stderr(sink)
            .spawn()
            .unwrap();
        ublk::wait_for_export(Server(server))
    };
    let last_event = || {
        let messages = fs::read_to_string(&log).unwrap();
        messages
            .lines()
            .filter_map(|line| line.strip_prefix("UBLK_BARRIER_AUDIT "))
            .map(|json| serde_json::from_str::<serde_json::Value>(json).unwrap())
            .filter(|row| row["type"] == "FLUSH")
            .last()
            .expect("kernel flush must have an audit event")
    };
    let held = stamp.generation.get() + 1;
    let (server, dev, sys) = attach_logged(
        stamp.generation.get(),
        blake3::Hash::from_bytes(stamp.digest).to_hex().as_str(),
    );
    let n = flushes(&sys);
    dev.sync_all().unwrap();
    assert!(flushes(&sys) > n);
    let success = last_event();
    assert_eq!(success["result"], "COMPLETED");
    assert_eq!(success["committed_root"], format!("0x{held:016x}"));
    let before = fs::read(&path).unwrap();
    let mut hits = before
        .windows(marker.len())
        .enumerate()
        .filter(|(_, b)| *b == marker);
    let pos = hits.next().unwrap().0 as u64;
    assert!(hits.next().is_none());
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(b"!", pos).unwrap();
    raw.sync_all().unwrap();
    // No data read, write or failed request has notified the owner. Its last
    // flush succeeded, but cannot supply the receipt for this clean fsync.
    let e = dev
        .sync_all()
        .expect_err("client flush reported the cached root after corruption");
    assert_eq!(e.raw_os_error(), Some(libc::EIO));
    let failed = last_event();
    assert!(failed["seq"].as_u64().unwrap() > success["seq"].as_u64().unwrap());
    assert_eq!(failed["result"], "FAILED");
    assert!(failed.get("committed_root").is_none());
    assert_eq!(fs::read(&path).unwrap()[pos as usize], b'!'); // No repair.
    raw.write_all_at(&marker[..1], pos).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(dev.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
    drop(raw);
    drop(dev);
    drop(server);
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "flush must not publish or repair any data"
    );
    let report = offline_status(&path, held);
    assert!(report.status.success());
    let status: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    let (server, dev, _) = attach_logged(held, status["root_digest"].as_str().unwrap());
    dev.sync_all().unwrap();
    let fresh = last_event();
    assert_eq!(fresh["result"], "COMPLETED");
    assert_eq!(fresh["committed_root"], format!("0x{:016x}", held + 1));
    drop(dev);
    drop(server);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn direct_sparse_read_requires_the_published_map_but_not_unrequested_data() {
    use std::os::unix::fs::OpenOptionsExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    let empty = p.create_volume(VOL, 128 * 1024).unwrap();
    let marker = b"unrequested-authenticated-volume-bytes";
    let mut first = vec![0x31; MAX_PAYLOAD];
    first[..marker.len()].copy_from_slice(marker);
    let expected = p.write_volume(VOL, 0, &first).unwrap();
    drop(p);
    let (server, dev, sys) = attach(&path, expected.generation.get());
    let direct = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::DIRECT.bits() as i32)
        .open(Path::new("/dev").join(sys.file_name().unwrap()))
        .unwrap();
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let mut page = Page([0x71; 4096]);
    direct.read_exact_at(&mut page.0, 0).unwrap();
    assert_eq!(&page.0[..MAX_PAYLOAD], &first);
    assert!(page.0[MAX_PAYLOAD..].iter().all(|b| *b == 0));
    let hole = 12288;
    let before = fs::read(&path).unwrap();
    let frames = before.chunks_exact(FRAME_BYTES);
    let find = |version: u64, obj: &[u8]| {
        let mut matches = frames.clone().enumerate().filter(|(_, b)| {
            &b[..8] == b"TIDEFRM\0"
                && &b[16..32] == obj
                && b[32..40] == version.to_le_bytes()
                && b[48..64] == VOL.0
        });
        let i = matches.next().unwrap().0;
        assert!(matches.next().is_none());
        i * FRAME_BYTES
    };
    let old = find(empty.generation.get(), b"TIDE:VOL:MAP:v1\0");
    let map = find(expected.generation.get(), b"TIDE:VOL:MAP:v1\0");
    let data = find(expected.generation.get(), b"TIDE:VOL:RAW:v1\0") + HEADER_BYTES;
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(b"!", data as u64).unwrap();
    raw.sync_all().unwrap();
    direct.read_exact_at(&mut page.0, hole).unwrap();
    assert_eq!(page.0, [0; 4096]);
    raw.write_all_at(&before[data..data + 1], data as u64)
        .unwrap();
    // Replace just the current manifest with a formerly valid manifest. The
    // requested range is a hole in both. Cached absence must not suffice.
    raw.write_all_at(&before[old..old + FRAME_BYTES], map as u64)
        .unwrap();
    raw.sync_all().unwrap();
    let e = direct
        .read_at(&mut page.0, hole)
        .expect_err("cached sparse hole returned without its published map");
    assert_eq!(e.raw_os_error(), Some(libc::EIO));
    raw.write_all_at(&before[map..map + FRAME_BYTES], map as u64)
        .unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        direct.read_at(&mut page.0, 0).unwrap_err().raw_os_error(),
        Some(libc::EIO)
    );
    drop(raw);
    drop(direct);
    drop(dev);
    drop(server);
    assert!(fs::read(&path).unwrap() == before);
    let (server, dev, _) = attach(&path, expected.generation.get() + 1);
    dev.read_exact_at(&mut page.0, 0).unwrap();
    assert_eq!(&page.0[..marker.len()], marker);
    drop(dev);
    drop(server);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn direct_block_write_requires_a_verified_source_and_safe_backup_rotation() {
    use std::os::unix::fs::OpenOptionsExt;
    use tidefs_canonical_frame::HEADER_BYTES;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    for fault in [
        "label",
        "prior-primary",
        "prior-backup",
        "catalog",
        "allocator",
        "lifecycle",
    ] {
        let path = t.path().join(fault);
        let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
        let created = pool.create_volume(VOL, 128 * 1024).unwrap();
        drop(pool);
        let roots = tidefs_local_member::MemberReader::open(&path, ID)
            .unwrap()
            .recover_root(created.generation.get())
            .unwrap()
            .roots;
        let (server, dev, sys) = attach(&path, created.generation.get());
        let held = created.generation.get() + 1;
        let before = fs::read(&path).unwrap();
        let prior_primary = (1 + (held - 1) % 2) * 4096;
        let at = match fault {
            "label" => (1 + held % 2) * 4096,
            // The next publication would overwrite this generation's backup.
            // Do not rotate away the only surviving copy.
            "prior-primary" => prior_primary,
            "prior-backup" => before.len() as u64 - LABEL_AREA_BYTES + prior_primary,
            "catalog" => roots.catalog.offset + HEADER_BYTES as u64,
            "allocator" => roots.allocator.offset + HEADER_BYTES as u64,
            _ => roots.lifecycle.offset + HEADER_BYTES as u64,
        };
        let mut damaged = before.clone();
        damaged[at as usize] ^= 1;
        let raw = OpenOptions::new().write(true).open(&path).unwrap();
        raw.write_all_at(&damaged[at as usize..at as usize + 1], at)
            .unwrap();
        raw.sync_all().unwrap();
        // Bypass page-cache admission: this reply belongs to the kernel request.
        let direct = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::DIRECT.bits() as i32)
            .open(Path::new("/dev").join(sys.file_name().unwrap()))
            .unwrap();
        #[repr(align(4096))]
        struct Page([u8; 4096]);
        let page = Page([0x51; 4096]);
        if fault == "prior-backup" {
            // This sector is the first target of rotation, not its witness.
            assert_eq!(direct.write_at(&page.0, 0).unwrap(), page.0.len());
            drop((raw, direct, dev, server));
            let r = tidefs_local_member::MemberReader::open(&path, ID).unwrap();
            let v = r.recover_pool(held + 1).unwrap();
            assert_eq!(v.stamp().generation.get(), held + 1);
            assert_eq!(v.read_volume(VOL, 0, 4096).unwrap(), page.0);
            continue;
        }
        assert_eq!(
            direct.write_at(&page.0, 0).expect_err(fault).raw_os_error(),
            Some(libc::EIO)
        );
        assert!(
            fs::read(&path).unwrap() == damaged,
            "write changed the member despite preexisting {fault} damage"
        );
        raw.write_all_at(&before[at as usize..at as usize + 1], at)
            .unwrap();
        raw.sync_all().unwrap();
        assert_eq!(
            direct.write_at(&page.0, 4096).unwrap_err().raw_os_error(),
            Some(libc::EIO)
        );
        drop(raw);
        drop(direct);
        drop(dev);
        drop(server);
        assert!(fs::read(&path).unwrap() == before);
        let r = tidefs_local_member::MemberReader::open(&path, ID).unwrap();
        let v = r.recover_pool(held).unwrap();
        assert_eq!(v.stamp().generation.get(), held);
        assert_eq!(v.read_volume(VOL, 0, 8192).unwrap(), [0; 8192]);
    }
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn largest_host_volume_serves_its_last_logical_block() {
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let capacity = (i64::MAX as u64).min(usize::MAX as u64) / 4096 * 4096;
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 40 * 4096).unwrap();
    let tip = pool.create_volume(VOL, capacity).unwrap();
    drop(pool);
    let (server, dev, sys) = attach(&path, tip.generation.get());
    assert_eq!(
        fs::read_to_string(sys.join("size")).unwrap().trim(),
        (capacity / 512).to_string()
    );
    let mut bytes = [0xff; 4096];
    dev.read_exact_at(&mut bytes, capacity - 4096).unwrap();
    assert_eq!(bytes, [0; 4096]);
    dev.write_all_at(&[0x5c; 4096], capacity - 4096).unwrap();
    dev.sync_all().unwrap();
    // Keep offset + length representable so this observes end-of-device,
    // not Linux rejecting a signed byte-range overflow before reaching ublk.
    assert_eq!(dev.read_at(&mut bytes[..1], capacity).unwrap(), 0);
    drop(dev);
    drop(server);
    let member = MemberReader::open(&path, ID).unwrap();
    assert_eq!(
        member
            .recover_pool(tip.generation.get() + 2)
            .unwrap()
            .read_volume(VOL, capacity - 4096, 4096)
            .unwrap(),
        [0x5c; 4096]
    );
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn pinned_attach_refuses_another_root_at_the_same_generation() {
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let fork = dir.path().join("fork");
    let size = 2 * LABEL_AREA_BYTES + 40 * FRAME_BYTES as u64;
    let mut p = LocalPool::create_new(&path, ID, size).unwrap();
    let base = p.create_volume(VOL, 8192).unwrap();
    drop(p);
    fs::copy(&path, &fork).unwrap();
    let change = |path: &Path, b| {
        let mut p = LocalPool::import(path, ID, base.generation.get()).unwrap();
        p.write_volume(VOL, 0, &[b; 4096]).unwrap()
    };
    let sibling = change(&fork, 0x11);
    let chosen = change(&path, 0x22);
    assert_eq!(sibling.generation, chosen.generation);
    assert_ne!(sibling.digest, chosen.digest);
    let floor = chosen.generation.get();
    let backup = size - LABEL_AREA_BYTES + (1 + floor % 2) * FRAME_BYTES as u64;
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(&[0; FRAME_BYTES], backup).unwrap();
    raw.sync_all().unwrap();
    drop(raw);
    let before = fs::read(&path).unwrap();
    let report = offline_status(&path, floor);
    assert!(report.status.success());
    let status: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    let reported = status["root_digest"].as_str().unwrap();
    assert_eq!(
        reported,
        blake3::Hash::from_bytes(chosen.digest).to_hex().as_str()
    );
    let pinned = |floor, digest: &str| {
        let mut c = export_command(&path, VOL, floor, None);
        c.args(["--expected-root-digest", digest]);
        c
    };
    // The noncanonical path must never silently discard the operator's pin.
    let noncanonical = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "block",
            "attach",
            "pool/volume",
            "--expected-root-digest",
            reported,
            "--devices",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(noncanonical.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&noncanonical.stderr).contains("--canonical-member"));
    let malformed = pinned(floor, "not-a-digest").output().unwrap();
    assert_eq!(malformed.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&malformed.stderr).contains("--expected-root-digest"));
    expect_refused(
        pinned(
            floor,
            blake3::Hash::from_bytes(sibling.digest).to_hex().as_str(),
        ),
        "RootDigestMismatch",
    );
    expect_refused(pinned(floor + 1, reported), "RootBelowFloor");
    assert!(
        fs::read(&path).unwrap() == before,
        "refusal repaired or advanced the member"
    );
    let (server, dev, _) = wait_for_device(Server(pinned(floor, reported).spawn().unwrap()), true);
    let mut first = [0; 4096];
    dev.read_exact_at(&mut first, 0).unwrap();
    assert_eq!(first, [0x22; 4096]);
    dev.write_all_at(&[0x33; 4096], 4096).unwrap();
    dev.sync_all().unwrap();
    drop(dev);
    drop(server);
    let after = fs::read(&path).unwrap();
    expect_refused(pinned(floor, reported), "RootDigestMismatch");
    assert!(
        fs::read(&path).unwrap() == after,
        "stale digest advanced the new root"
    );
    let member = MemberReader::open(&path, ID).unwrap();
    let view = member.recover_pool(floor + 2).unwrap();
    assert_eq!(view.stamp().generation.get(), floor + 2);
    assert_eq!(view.read_volume(VOL, 4096, 4096).unwrap(), [0x33; 4096]);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn export_selects_volume_before_root_repair_and_uses_its_geometry() {
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 80 * FRAME_BYTES as u64;
    let other = DatasetId([2; 16]);
    let fsid = DatasetId([3; 16]);
    let mut p = LocalPool::create_new(&path, ID, size).unwrap();
    let oversized = DatasetId([6; 16]);
    p.create_volume(oversized, 1u64 << 63).unwrap();
    p.create_volume(other, 8192).unwrap();
    p.write_volume(other, 0, &[0x21; 4096]).unwrap();
    p.create_filesystem(fsid).unwrap();
    p.create_volume(VOL, 16384).unwrap();
    let tip = p.write_volume(VOL, 0, &[0x43; 4096]).unwrap();
    drop(p);
    let floor = tip.generation.get();
    let inspect = || {
        let out = offline_status(&path, floor);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let old = inspect();
    // Advance exactly once: the inspected root is still present but no longer the tip.
    drop(LocalPool::import(&path, ID, floor).unwrap());
    let held = floor + 1;
    let slot = (1 + held % 2) * FRAME_BYTES as u64;
    let backup = size - LABEL_AREA_BYTES + slot;
    let raw = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut primary = [0; FRAME_BYTES];
    raw.read_exact_at(&mut primary, slot).unwrap();
    assert_ne!(primary, [0; FRAME_BYTES]);
    raw.write_all_at(&[0; FRAME_BYTES], backup).unwrap();
    raw.sync_all().unwrap();
    let image = fs::read(&path).unwrap();
    let current = inspect();
    assert_eq!(current["generation"], held);
    assert_ne!(old["root_digest"], current["root_digest"]);
    assert_eq!(current["root_copies_match"], false);
    let command = |id, report: &serde_json::Value| {
        let mut cmd = export_command(&path, id, floor, None);
        cmd.arg("--expected-root-digest")
            .arg(report["root_digest"].as_str().unwrap());
        cmd
    };
    for (id, inspected, why) in [
        (VOL, &old, "RootDigestMismatch"),
        (
            oversized,
            &current,
            "capacity exceeds the host ublk address range",
        ),
        (DatasetId([5; 16]), &current, "VolumeNotFound"),
        (fsid, &current, "dataset is a filesystem"),
    ] {
        expect_refused(command(id, inspected), why);
        assert!(
            fs::read(&path).unwrap() == image,
            "refused export changed member"
        );
    }
    for (report, why) in [
        (&old, "RootDigestMismatch"),
        (&current, "capacity exceeds the host ublk address range"),
    ] {
        let mut reader = command(oversized, report);
        reader.arg("--read-only");
        expect_refused(reader, why);
        assert!(
            fs::read(&path).unwrap() == image,
            "read-only refusal changed the member"
        );
    }
    let (server, dev, sys) = wait_for_device(Server(command(VOL, &current).spawn().unwrap()), true);
    let mut repaired = [0; FRAME_BYTES];
    raw.read_exact_at(&mut repaired, backup).unwrap();
    assert_eq!(repaired, primary);
    assert_eq!(fs::read_to_string(sys.join("size")).unwrap().trim(), "32");
    let mut found = [0; 4096];
    dev.read_exact_at(&mut found, 0).unwrap();
    assert_eq!(found, [0x43; 4096]);
    dev.write_all_at(&[0x65; 4096], 8192).unwrap();
    dev.sync_all().unwrap();
    drop(dev);
    drop(server);
    let member = MemberReader::open(&path, ID).unwrap();
    let view = member.recover_pool(held + 2).unwrap();
    assert_eq!(view.stamp().generation.get(), held + 2);
    assert_eq!(view.read_volume(VOL, 8192, 4096).unwrap(), [0x65; 4096]);
    assert_eq!(view.read_volume(other, 0, 4096).unwrap(), [0x21; 4096]);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn shared_read_only_exports_need_no_takeover_space_or_descriptor_repair() {
    use tidefs_canonical_frame::FRAME_BYTES;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 80 * FRAME_BYTES as u64;
    let other = DatasetId([2; 16]);
    let fsid = DatasetId([3; 16]);
    let mut p = LocalPool::create_new(&path, ID, size).unwrap();
    p.create_volume(other, 8192).unwrap();
    p.write_volume(other, 0, &[0x21; 4096]).unwrap();
    p.create_filesystem(fsid).unwrap();
    p.create_volume(VOL, 16384).unwrap();
    let tip = p.write_volume(VOL, 4096, &[0x43; 4096]).unwrap();
    drop(p);
    let floor = tip.generation.get();
    let inspect = || {
        let out = offline_status(&path, floor);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let old = inspect();
    drop(LocalPool::import(&path, ID, floor).unwrap());
    let g = floor + 1;
    let backup = size - LABEL_AREA_BYTES;
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(&[0; FRAME_BYTES], backup + (1 + g % 2) * FRAME_BYTES as u64)
        .unwrap();
    raw.write_all_at(b"!", backup - 1).unwrap();
    raw.sync_all().unwrap();
    drop(raw);
    let before = fs::read(&path).unwrap();
    let current = inspect();
    assert_eq!(current["generation"], g);
    assert_ne!(current["root_digest"], old["root_digest"]);
    assert_eq!(current["root_copies_match"], false);
    let readonly = |id, floor, inspected: &serde_json::Value| {
        let mut cmd = export_command(&path, id, floor, None);
        cmd.arg("--read-only")
            .arg("--expected-root-digest")
            .arg(inspected["root_digest"].as_str().unwrap());
        cmd
    };
    expect_refused(
        export_command(&path, VOL, g, None),
        "no space left on device",
    );
    expect_refused(readonly(VOL, floor, &old), "RootDigestMismatch");
    expect_refused(readonly(VOL, g + 1, &current), "RootBelowFloor");
    expect_refused(readonly(fsid, g, &current), "dataset is a filesystem");
    let (a, dev, sys) = wait_for_device(
        Server(readonly(VOL, floor, &current).spawn().unwrap()),
        false,
    );
    let (b, sibling, sysb) = wait_for_device(
        Server(readonly(other, floor, &current).spawn().unwrap()),
        false,
    );
    for (sys, sectors) in [(&sys, "32"), (&sysb, "16")] {
        assert_eq!(fs::read_to_string(sys.join("ro")).unwrap().trim(), "1");
        assert_eq!(
            fs::read_to_string(sys.join("queue/discard_max_hw_bytes"))
                .unwrap()
                .trim(),
            "0"
        );
        let dev_id = sys
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("ublkb")
            .unwrap()
            .parse()
            .unwrap();
        let error =
            tidefs_block_volume_adapter_ublk_control_runtime::trim_range_blkdev(dev_id, 0, 4096)
                .unwrap_err();
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::ReadOnlyFilesystem
                    | std::io::ErrorKind::Unsupported
            ),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(sys.join("size")).unwrap().trim(),
            sectors
        );
    }
    let mut bytes = [0xff; 8192];
    dev.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(bytes[..4096], [0; 4096]);
    assert_eq!(bytes[4096..], [0x43; 4096]);
    sibling.read_exact_at(&mut bytes[..4096], 0).unwrap();
    assert_eq!(bytes[..4096], [0x21; 4096]);
    let node = Path::new("/dev").join(sys.file_name().unwrap());
    let error = OpenOptions::new()
        .write(true)
        .open(node)
        .and_then(|f| f.write_all_at(&[0x77; 4096], 0).and_then(|()| f.sync_all()))
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
        ),
        "{error}"
    );
    let out = offline_status(&path, g);
    assert!(out.status.success());
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["generation"], g);
    assert_eq!(status["root_copies_match"], false);
    expect_refused(export_command(&path, VOL, g, None), "MemberBusy");
    drop(dev);
    drop(a);
    expect_refused(export_command(&path, VOL, g, None), "MemberBusy");
    drop(sibling);
    drop(b);
    expect_refused(
        export_command(&path, VOL, g, None),
        "no space left on device",
    );
    assert!(
        fs::read(&path).unwrap() == before,
        "read-only export changed member bytes"
    );
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn direct_sparse_writes_preserve_the_tail_at_exact_append_budget() {
    for carry in [false, true] {
        exact_budget_write(carry);
    }
}

fn exact_budget_write(carry: bool) {
    use std::os::unix::fs::OpenOptionsExt;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let mut pool =
        LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 15 * FRAME_BYTES as u64).unwrap();
    pool.create_volume(VOL, 8192).unwrap();
    let mut expected = vec![0; 8192];
    expected[..4096].fill(0x71);
    expected[4096..4100].copy_from_slice(b"tail");
    let prior = pool.write_volume(VOL, 0, &expected[..4100]).unwrap();
    // Hole case: the first chunk becomes a hole, the second keeps a tail.
    // Carry case: the first chunk matches; only the second chunk changes.
    // Both need one data frame and map, catalog and allocator.
    assert_eq!(
        pool.view().unwrap().remaining_append_bytes(),
        4 * FRAME_BYTES as u64
    );
    drop(pool);
    let (mut server, dev, sys) = attach(&member, prior.generation.get());
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(rustix::fs::OFlags::DIRECT.bits() as i32)
        .open(Path::new("/dev").join(sys.file_name().unwrap()))
        .unwrap();
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let mut request = Page([0; 4096]);
    if carry {
        request.0[..tidefs_canonical_frame::MAX_PAYLOAD].fill(0x71);
    }
    direct
        .write_all_at(&request.0, 0)
        .unwrap_or_else(|e| panic!("one changed data frame must fit (carry={carry}): {e}"));
    direct.sync_all().unwrap();
    expected[..4096].copy_from_slice(&request.0);
    let mut out = Page([1; 4096]);
    for i in 0..2 {
        direct.read_exact_at(&mut out.0, (i * 4096) as u64).unwrap();
        assert_eq!(&out.0, &expected[i * 4096..(i + 1) * 4096]);
    }
    server.0.kill().unwrap();
    assert!(!server.0.wait().unwrap().success());
    drop((direct, dev, server));
    let reader = MemberReader::open(&member, ID).unwrap();
    let view = reader.recover_pool(prior.generation.get() + 2).unwrap();
    assert_eq!(view.stamp().generation.get(), prior.generation.get() + 2);
    assert_eq!(view.remaining_append_bytes(), 0);
    assert_eq!(view.read_volume(VOL, 0, 8192).unwrap(), expected);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn block_discard_preserves_both_edges_and_repeats_on_a_full_member() {
    use tidefs_block_volume_adapter_ublk_control_runtime::trim_range_blkdev;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut p =
        LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 19 * FRAME_BYTES as u64).unwrap();
    p.create_volume(VOL, 1024 * 1024).unwrap();
    let mut expected: Vec<u8> = (0..4 * 4096).map(|i| (1 + i % 251) as u8).collect();
    let prior = p.write_volume(VOL, 0, &expected).unwrap();
    assert_eq!(
        p.view().unwrap().remaining_append_bytes(),
        5 * FRAME_BYTES as u64
    );
    drop(p);
    let (mut server, dev, sys) = attach(&path, prior.generation.get());
    let n = sys
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("ublkb")
        .unwrap()
        .parse()
        .unwrap();
    trim_range_blkdev(n, 4096, 8192)
        .expect("writable canonical volume must accept bounded BLKDISCARD");
    dev.sync_all().unwrap();
    assert_eq!(
        fs::read_to_string(sys.join("queue/discard_granularity"))
            .unwrap()
            .trim(),
        "4096"
    );
    assert_eq!(
        fs::read_to_string(sys.join("queue/discard_max_hw_bytes"))
            .unwrap()
            .trim(),
        "131072"
    );
    let full = fs::read(&path).unwrap();
    // Dropping another mapping still needs metadata; a full member cannot do it.
    let error = trim_range_blkdev(n, 0, 4096).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENOSPC), "{error}");
    assert!(full == fs::read(&path).unwrap());
    trim_range_blkdev(n, 4096, 8192)
        .expect("repeated discard must fit without another publication");
    dev.sync_all().unwrap();
    assert!(full == fs::read(&path).unwrap());
    server.0.kill().unwrap();
    assert!(!server.0.wait().unwrap().success());
    drop((dev, server));
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(prior.generation.get() + 2).unwrap();
    assert_eq!(view.stamp().generation.get(), prior.generation.get() + 2);
    assert_eq!(view.remaining_append_bytes(), 0);
    expected[4096..12288].fill(0);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn block_zeroout_preserves_mappings_without_allocating_holes() {
    use std::os::fd::AsRawFd;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool =
        LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 21 * FRAME_BYTES as u64).unwrap();
    pool.create_volume(VOL, 16384).unwrap();
    pool.write_volume(VOL, 16, b"erase me").unwrap();
    let stamp = pool.write_volume(VOL, 8200, b"keep me").unwrap();
    assert_eq!(
        pool.view().unwrap().remaining_append_bytes(),
        7 * FRAME_BYTES as u64
    );
    drop(pool);
    let (mut server, dev, sys) = attach(&path, stamp.generation.get());
    assert_eq!(
        fs::read_to_string(sys.join("queue/write_zeroes_max_bytes"))
            .unwrap()
            .trim(),
        "131072"
    );
    // Covers one live chunk, one hole, and the zero prefix of another live chunk.
    let range = [0u64, 8192];
    let zeroout = || {
        // SAFETY: Linux BLKZEROOUT reads two u64s from this live array. The fd
        // is the writable block device created for this test in an isolated VM.
        let rc = unsafe { libc::ioctl(dev.as_raw_fd(), libc::_IO(0x12, 127), range.as_ptr()) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    for _ in 0..2 {
        zeroout().unwrap();
        dev.sync_all().unwrap();
    }
    // Unlike discard, even a matching zero write must publish a successor.
    let full = fs::read(&path).unwrap();
    let err = zeroout().unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::ENOSPC), "{err}");
    // Coverage totals alone cannot distinguish a retained mapping from a
    // mapping accidentally moved into its neighbouring hole. With no append
    // space only the already-unmapped range can be discarded successfully.
    let n = sys
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("ublkb")
        .unwrap()
        .parse()
        .unwrap();
    use tidefs_block_volume_adapter_ublk_control_runtime::trim_range_blkdev;
    assert_eq!(
        trim_range_blkdev(n, 0, 4096).unwrap_err().raw_os_error(),
        Some(libc::ENOSPC)
    );
    trim_range_blkdev(n, 4096, 4096).expect("zeroout must not map the interior hole");
    assert!(full == fs::read(&path).unwrap());
    server.0.kill().unwrap();
    assert!(!server.0.wait().unwrap().success());
    drop((dev, server));
    let report = offline_status(&path, stamp.generation.get() + 3);
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(
        status["datasets"][0]["volume_mapped_bytes"], 8064,
        "BLKZEROOUT lost a mapped chunk or filled a hole"
    );
    assert_eq!(status["datasets"][0]["volume_hole_bytes"], 8320);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(stamp.generation.get() + 3).unwrap();
    assert_eq!(view.stamp().generation.get(), stamp.generation.get() + 3);
    // The first zeroout changes one data frame. Both requests publish three metadata frames.
    assert_eq!(view.remaining_append_bytes(), 0);
    let mut expected = vec![0; 16384];
    expected[8200..8207].copy_from_slice(b"keep me");
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn offline_resize_changes_the_next_block_geometry() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 40 * 4096).unwrap();
    let base = pool.create_volume(VOL, 8192).unwrap().generation.get();
    drop(pool);
    let resize = |size: u64, floor: u64, digest: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args([
            "volume",
            "resize",
            &format!("{}/{}", "07".repeat(16), "04".repeat(16)),
            "--canonical-member",
            &"08".repeat(16),
            "--minimum-generation",
            &floor.to_string(),
            "--size",
            &size.to_string(),
            "--json",
            "--devices",
        ])
        .arg(&path);
        if let Some(d) = digest {
            cmd.args(["--expected-root-digest", d]);
        }
        let output = cmd.output().unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stderr)));
        assert_eq!(report["ok"], output.status.success());
        report
    };
    let (srv, dev, _) = attach(&path, base);
    let pattern: Vec<_> = (0..4096).map(|i| (i % 251 + 1) as u8).collect();
    dev.write_all_at(&pattern, 4096).unwrap();
    dev.sync_all().unwrap();
    assert!(resize(24576, base, None)["error"]
        .as_str()
        .unwrap()
        .contains("MemberBusy"));
    drop(dev);
    drop(srv);
    let grown = resize(24576, base, None);
    assert_eq!(grown["volume_capacity_bytes"], 24576);
    let g = grown["generation"].as_u64().unwrap();
    let bytes = fs::read(&path).unwrap();
    let digest = grown["root_digest"].as_str().unwrap();
    assert!(resize(16384, g, Some(&"00".repeat(32)))["error"]
        .as_str()
        .unwrap()
        .contains("RootDigestMismatch"));
    assert_eq!(
        resize(24576, g, Some(digest))["root_digest"],
        grown["root_digest"]
    );
    assert!(resize(4096, g, None)["error"]
        .as_str()
        .unwrap()
        .contains("VolumeTailAllocated"));
    assert!(resize(16384, g + 1, None)["error"]
        .as_str()
        .unwrap()
        .contains("RootBelowFloor"));
    assert!(
        fs::read(&path).unwrap() == bytes,
        "no-op or refusal modified the member"
    );
    let (srv, dev, sys) = attach(&path, g);
    assert_eq!(fs::read_to_string(sys.join("size")).unwrap().trim(), "48");
    let mut observed = vec![0xff; 24576 - 4096];
    dev.read_exact_at(&mut observed, 4096).unwrap();
    assert_eq!(&observed[..4096], &pattern);
    assert!(observed[4096..].iter().all(|&b| b == 0));
    drop(dev);
    drop(srv);
    let shrunk = resize(16384, g, None);
    let (srv, dev, sys) = attach(&path, shrunk["generation"].as_u64().unwrap());
    assert_eq!(fs::read_to_string(sys.join("size")).unwrap().trim(), "32");
    assert_eq!(dev.read_at(&mut observed[..4096], 16384).unwrap(), 0);
    dev.read_exact_at(&mut observed[..4096], 4096).unwrap();
    assert_eq!(&observed[..4096], &pattern);
    drop(dev);
    drop(srv);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn read_only_volume_beside_retirement_returns_live_bytes_and_holes() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let image=zstd::bulk::decompress(include_bytes!("../../../crates/tidefs-local-member/tests/fixtures/live-volume-with-retirement.img.zst"),2293760).unwrap();
    fs::write(&path, &image).unwrap();
    let digest = "de6f38129e26eb8575e0cbe1a9f8776d399c2129ea4933184012abb8b605a50a";
    let command = |id, ro, want: &str| {
        let mut cmd = export_command(&path, id, 7, None);
        if ro {
            cmd.arg("--read-only");
        }
        cmd.arg("--expected-root-digest").arg(want);
        cmd
    };
    let (server, dev, sys) =
        wait_for_device(Server(command(VOL, true, digest).spawn().unwrap()), false);
    assert_eq!(fs::read_to_string(sys.join("ro")).unwrap().trim(), "1");
    assert_eq!(fs::read_to_string(sys.join("size")).unwrap().trim(), "32");
    let mut bytes = [0xff; 16384];
    dev.read_exact_at(&mut bytes, 0).unwrap();
    let mut expected = [0; 16384];
    expected[8192..8704].fill(0x5a);
    assert!(bytes == expected, "unexpected mapped data or hole contents");
    let node = Path::new("/dev").join(sys.file_name().unwrap());
    let error = OpenOptions::new()
        .write(true)
        .open(node)
        .and_then(|f| f.write_all_at(&[0x76; 512], 0).and_then(|()| f.sync_all()))
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
        ),
        "{error}"
    );
    drop(dev);
    drop(server);
    expect_refused(
        command(DatasetId([6; 16]), true, digest),
        "has a retirement record",
    );
    expect_refused(command(VOL, true, &"ff".repeat(32)), "RootDigestMismatch");
    expect_refused(command(VOL, false, digest), "has a retirement record");
    assert!(fs::read(&path).unwrap() == image);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn auxiliary_pack_body_failure_leaves_no_named_partial_file() {
    aux_pack_prepare_failure(false);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn auxiliary_linked_pack_sync_failure_retires_only_the_created_pack() {
    aux_pack_prepare_failure(true);
}

fn pack_fault_library(dir: &Path) -> PathBuf {
    let library = dir.join("fail_pack_prepare.so");
    assert!(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&library)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/canonical_block/fail_pack_prepare.c"))
        .arg("-ldl")
        .status()
        .unwrap()
        .success());
    library
}

fn aux_pack_prepare_failure(fail_directory_sync: bool) {
    use std::{
        os::{
            fd::AsRawFd,
            unix::fs::{DirBuilderExt, OpenOptionsExt},
        },
        process::Stdio,
    };
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    #[repr(align(4096))]
    struct Pages([u8; 12288]);
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let packs = t.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&packs).unwrap();
    let foreign = packs.join(format!("{}.tpack", "ab".repeat(32)));
    if fail_directory_sync {
        fs::write(&foreign, b"preexisting output").unwrap();
    }
    let library = pack_fault_library(t.path());
    let sent = Pages([0x19; 12288]);
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 160 * 4096).unwrap();
    pool.create_volume(VOL, 4 * 4096).unwrap();
    let floor = pool.write_volume(VOL, 0, &sent.0).unwrap().generation.get();
    drop(pool);

    let notice = t.path().join("prepare-failed");
    let log = t.path().join("attach.log");
    let mut command = export_command(&member, VOL, floor, None);
    command
        .arg("--pack-copy-dir")
        .arg(&packs)
        .args(["--pack-bytes", "12288", "--pack-follow"])
        .env("LD_PRELOAD", &library)
        .env("TIDEFS_TEST_AUX_PACK_DIR", packs.canonicalize().unwrap())
        .env("TIDEFS_TEST_AUX_PACK_FAULT", &notice)
        .stderr(Stdio::from(File::create(&log).unwrap()));
    if fail_directory_sync {
        command.env("TIDEFS_TEST_AUX_PACK_SYNC_FAULT", "1");
    }
    let (server, dev, _) = wait_for_device(Server(command.spawn().unwrap()), true);
    let end = Instant::now() + Duration::from_secs(8);
    while !notice.exists() {
        assert!(
            Instant::now() < end,
            "fault not reached: {}",
            fs::read_to_string(&log).unwrap()
        );
        thread::sleep(Duration::from_millis(10));
    }
    if fail_directory_sync {
        let files = fs::read_dir(&packs)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path != &foreign)
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1, "failure must follow publication of a name");
        assert_eq!(fs::metadata(&files[0]).unwrap().len(), 12288);
    }
    let direct = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    let mut got = Pages([0; 12288]);
    direct.read_exact_at(&mut got.0, 0).unwrap();
    assert!(got.0 == sent.0);
    drop(direct);
    drop(dev);
    stop_export(server);
    let events = fs::read_to_string(log).unwrap();
    assert!(events.contains("Input/output error"), "{events}");
    assert!(events.contains("auxiliary pack reads=0 "), "{events}");
    if fail_directory_sync {
        assert_eq!(fs::read(&foreign).unwrap(), b"preexisting output");
    }
    assert_eq!(
        fs::read_dir(&packs).unwrap().count(),
        usize::from(fail_directory_sync),
        "a failed prepare left a new pack after clean detach"
    );
    if fail_directory_sync {
        assert!(events.contains(" retired=1 "), "{events}");
    }
    assert!(!events.contains("detach retirement stopped:"), "{events}");
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    let view = reader.recover_pool(floor).unwrap();
    assert!(view.read_volume(VOL, 0, sent.0.len()).unwrap() == sent.0);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn auxiliary_unlink_is_credited_only_after_directory_sync() {
    use std::{
        os::{
            fd::AsRawFd,
            unix::fs::{symlink, DirBuilderExt, OpenOptionsExt},
        },
        process::Stdio,
    };
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    for persistent in [false, true] {
        let t = tempfile::tempdir().unwrap();
        let member = t.path().join("member");
        let packs = t.path().join("packs");
        fs::DirBuilder::new().mode(0o700).create(&packs).unwrap();
        let foreign = packs.join(format!("{}.tpack", "c2".repeat(32)));
        fs::write(&foreign, b"preexisting output").unwrap();
        let library = pack_fault_library(t.path());
        let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 160 * 4096).unwrap();
        pool.create_volume(VOL, 4 * 4096).unwrap();
        let floor = pool.write_volume(VOL, 0, &[0x19; 4096]).unwrap().generation.get();
        drop(pool);

        let log = t.path().join("attach.log");
        let notice = t.path().join("sync-failed");
        let retiring = t.path().join("retiring-pack");
        let mut command = export_command(&member, VOL, floor, None);
        command
            .arg("--pack-copy-dir")
            .arg(&packs)
            .args(["--pack-bytes", "12288", "--pack-follow"])
            .env("LD_PRELOAD", &library)
            .env("TIDEFS_TEST_AUX_PACK_DIR", packs.canonicalize().unwrap())
            .env("TIDEFS_TEST_AUX_PACK_FAULT", &notice)
            .env("TIDEFS_TEST_AUX_RETIRING_PACK", &retiring)
            .stderr(Stdio::from(File::create(&log).unwrap()));
        if persistent {
            command.env("TIDEFS_TEST_AUX_RETIRE_PERSISTENT", "1");
        }
        let (server, dev, _) = wait_for_device(Server(command.spawn().unwrap()), true);
        let end = Instant::now() + Duration::from_secs(8);
        let old = loop {
            if let Some(path) = fs::read_dir(&packs)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p != &foreign)
            {
                break path;
            }
            assert!(
                Instant::now() < end,
                "no pack: {}",
                fs::read_to_string(&log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        };
        let direct = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
            .unwrap();
        let mut got = Page([0; 4096]);
        wait_for_pack_read(&old, || {
            direct.read_exact_at(&mut got.0, 0).unwrap();
            assert_eq!(got.0, [0x19; 4096]);
        });
        symlink(&old, &retiring).unwrap();
        let next = Page([0x83; 4096]);
        direct.write_all_at(&next.0, 0).unwrap();
        direct.sync_all().unwrap();
        let end = Instant::now() + Duration::from_secs(8);
        while !notice.exists() {
            assert!(
                Instant::now() < end,
                "retirement sync not reached: {}",
                fs::read_to_string(&log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!old.exists(), "fault must follow unlink");
        direct.read_exact_at(&mut got.0, 0).unwrap();
        assert_eq!(got.0, next.0);
        drop(direct);
        drop(dev);
        stop_export(server);
        let events = fs::read_to_string(log).unwrap();
        assert!(events.contains("Input/output error"), "{events}");
        assert_eq!(fs::read(&foreign).unwrap(), b"preexisting output");
        if persistent {
            assert!(events.contains("detach retirement stopped:"), "{events}");
            assert!(events.contains(" retired=0 "), "{events}");
            assert_eq!(fs::read_dir(&packs).unwrap().count(), 2);
        } else {
            assert!(!events.contains("detach retirement stopped:"), "{events}");
            assert!(events.contains(" retired=2 "), "{events}");
            assert_eq!(fs::read_dir(&packs).unwrap().count(), 1);
        }
        let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
        let view = reader.recover_pool(floor + 1).unwrap();
        assert_eq!(view.read_volume(VOL, 0, 4096).unwrap(), next.0);
    }
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn auxiliary_follow_stops_after_unconfirmed_retirement() {
    use std::{
        os::{
            fd::AsRawFd,
            unix::fs::{DirBuilderExt, OpenOptionsExt},
        },
        process::Stdio,
    };
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    for conflicting_name in [true, false] {
        let t = tempfile::tempdir().unwrap();
        let member = t.path().join("member");
        let packs = t.path().join("packs");
        fs::DirBuilder::new().mode(0o700).create(&packs).unwrap();
        let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 160 * 4096).unwrap();
        pool.create_volume(VOL, 4 * 4096).unwrap();
        let floor = pool.write_volume(VOL, 0, &[0x21; 4096]).unwrap().generation.get();
        drop(pool);

        let log = t.path().join("attach.log");
        let mut cmd = export_command(&member, VOL, floor, None);
        cmd.arg("--pack-copy-dir")
            .arg(&packs)
            .args(["--pack-bytes", "12288", "--pack-follow"])
            .stderr(Stdio::from(File::create(&log).unwrap()));
        let (server, dev, _) = wait_for_device(Server(cmd.spawn().unwrap()), true);
        let direct = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
            .unwrap();
        let wait_new = |excluded: Option<&Path>| {
            let end = Instant::now() + Duration::from_secs(8);
            loop {
                if let Some(path) = fs::read_dir(&packs)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|path| Some(path.as_path()) != excluded)
                {
                    break path;
                }
                assert!(Instant::now() < end, "no new auxiliary pack");
                thread::sleep(Duration::from_millis(10));
            }
        };
        let mut got = Page([0; 4096]);
        let first = wait_new(None);
        wait_for_pack_read(&first, || {
            direct.read_exact_at(&mut got.0, 0).unwrap();
            assert_eq!(got.0, [0x21; 4096]);
        });
        let displaced = t.path().join("displaced-pack");
        fs::rename(&first, &displaced).unwrap();
        let displaced_bytes = fs::read(&displaced).unwrap();
        if conflicting_name {
            fs::write(&first, b"unrelated replacement").unwrap();
        }
        let second = Page([0x36; 4096]);
        direct.write_all_at(&second.0, 0).unwrap();
        direct.sync_all().unwrap();
        let successor = wait_new(Some(&first));
        wait_for_pack_read(&successor, || {
            direct.read_exact_at(&mut got.0, 0).unwrap();
            assert_eq!(got.0, second.0);
        });
        let latest = Page([0x47; 4096]);
        direct.write_all_at(&latest.0, 0).unwrap();
        direct.sync_all().unwrap();
        // Allow several idle-poll periods. An unconfirmed retirement must
        // not let the next capture supersede this still-installed copy.
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            direct.read_exact_at(&mut got.0, 0).unwrap();
            assert_eq!(got.0, latest.0);
            assert!(
                successor.exists(),
                "follow kept replacing packs after loss of custody"
            );
            assert_eq!(
                fs::read_dir(&packs).unwrap().count(),
                1 + usize::from(conflicting_name),
                "follow kept writing packs after loss of custody"
            );
            thread::sleep(Duration::from_millis(20));
        }
        drop(direct);
        drop(dev);
        stop_export(server);
        let report = fs::read_to_string(log).unwrap();
        assert!(
            report.contains("auxiliary pack retirement could not be confirmed"),
            "{report}"
        );
        assert!(report.contains(" retired=1 "), "{report}");
        assert_eq!(
            fs::read_dir(&packs).unwrap().count(),
            usize::from(conflicting_name)
        );
        assert_eq!(fs::read(&displaced).unwrap(), displaced_bytes);
        if conflicting_name {
            assert_eq!(fs::read(&first).unwrap(), b"unrelated replacement");
        }
        let member = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
        let reopened = member.recover_pool(floor + 2).unwrap();
        assert_eq!(reopened.read_volume(VOL, 0, 4096).unwrap(), latest.0);
    }
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn auxiliary_follow_detach_retires_only_its_own_packs() {
    use std::{
        collections::BTreeSet,
        os::{
            fd::AsRawFd,
            unix::fs::{DirBuilderExt, OpenOptionsExt},
        },
        process::Stdio,
    };
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let packs = t.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&packs).unwrap();
    let data = [0x49; 4096];
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 160 * 4096).unwrap();
    pool.create_volume(VOL, 4 * 4096).unwrap();
    let floor = pool.write_volume(VOL, 0, &data).unwrap().generation.get();
    drop(pool);

    let objects = || {
        fs::read_dir(&packs)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<BTreeSet<_>>()
    };
    let mut earlier = BTreeSet::new();
    let mut retained = Vec::new();
    for follow in [false, true, true] {
        let log = t.path().join("attach.log");
        let mut command = export_command(&member, VOL, floor, None);
        command
            .arg("--pack-copy-dir")
            .arg(&packs)
            .args(["--pack-bytes", "12288"])
            .stderr(Stdio::from(File::create(&log).unwrap()));
        if follow {
            command.arg("--pack-follow");
        }
        let (server, dev, _) = wait_for_device(Server(command.spawn().unwrap()), true);
        let deadline = Instant::now() + Duration::from_secs(8);
        let pack = loop {
            let now = objects();
            if let Some(path) = now.difference(&earlier).next() {
                break path.clone();
            }
            assert!(
                Instant::now() < deadline,
                "{}",
                fs::read_to_string(&log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        };
        let direct = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
            .unwrap();
        let mut got = Page([0; 4096]);
        wait_for_pack_read(&pack, || {
            direct.read_exact_at(&mut got.0, 0).unwrap();
            assert_eq!(got.0, data);
        });
        let pack_bytes = fs::read(&pack).unwrap();
        assert_eq!(pack_bytes.len(), 12288);
        drop(direct);
        drop(dev);
        stop_export(server);
        if !follow {
            retained = pack_bytes;
            earlier.insert(pack);
        }
        assert_eq!(objects(), earlier, "follow detach left a new pack");
        assert_eq!(fs::read(earlier.first().unwrap()).unwrap(), retained);
        if follow {
            assert!(fs::read_to_string(log).unwrap().contains(" retired=1 "));
        }
    }
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        reader
            .recover_pool(floor)
            .unwrap()
            .read_volume(VOL, 0, data.len())
            .unwrap(),
        data
    );
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn auxiliary_packs_refresh_retire_and_fall_back_on_the_same_block_fd() {
    use std::{
        io::Read,
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
        process::Stdio,
    };
    #[repr(align(4096))]
    struct Pages([u8; 12288]);
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let packs = t.path().join("packs");
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&packs).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 160 * 4096).unwrap();
    pool.create_volume(VOL, 4 * 4096).unwrap();
    let mut data = Pages([0x19; 12288]);
    let floor = pool.write_volume(VOL, 0, &data.0).unwrap().generation.get();
    drop(pool);
    let command = |bytes: &str| {
        let mut c = export_command(&member, VOL, floor, None);
        c.arg("--pack-copy-dir")
            .arg(&packs)
            .args(["--pack-bytes", bytes, "--pack-follow"]);
        c
    };
    let before = fs::read(&member).unwrap();
    expect_refused(command("4096"), "InvalidPackTarget");
    assert_eq!(fs::read(&member).unwrap(), before);
    let log = t.path().join("attach.log");
    let server = Server(
        command("12288")
            .stderr(Stdio::from(File::create(&log).unwrap()))
            .spawn()
            .unwrap(),
    );
    let (server, dev, _) = ublk::wait_for_export(server);
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    let objects = || {
        fs::read_dir(&packs)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>()
    };
    let wait_replacement = |old: &[PathBuf]| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let now = objects();
            if now.len() == 2
                && now
                    .iter()
                    .all(|p| fs::metadata(p).is_ok_and(|m| m.len() == 12288))
                && old.iter().all(|p| !p.exists())
            {
                return now;
            }
            assert!(
                Instant::now() < deadline,
                "expected two refreshed objects, got {now:?}: {}",
                fs::read_to_string(&log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    let mut old = wait_replacement(&[]);
    let mut got = Pages([0; 12288]);
    wait_for_pack_read(&old[0], || {
        direct.read_exact_at(&mut got.0, 0).unwrap();
        assert_eq!(got.0, data.0);
    });
    // Both packs hold two selected frames. Observe OPEN and CLOSE so Linux
    // cannot coalesce consecutive OPEN events from two separate descriptors.
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    for path in &old {
        inotify::add_watch(&watch, path, WatchFlags::OPEN | WatchFlags::CLOSE_NOWRITE).unwrap();
    }
    let mut event_buf = [std::mem::MaybeUninit::uninit(); 1024];
    let mut events = inotify::Reader::new(&watch, &mut event_buf);
    for _ in 0..4 {
        direct.read_exact_at(&mut got.0, 0).unwrap();
        assert_eq!(got.0, data.0);
        let mut opens = 0;
        loop {
            match events.next() {
                Ok(e) => opens += usize::from(e.events().contains(ReadFlags::OPEN)),
                Err(rustix::io::Errno::WOULDBLOCK) => break,
                Err(e) => panic!("pack open count: {e}"),
            }
        }
        assert_eq!(opens, 2, "one checked descriptor per pack and read");
    }
    drop(watch);
    // The second body frame of an already checked pack still needs its own
    // verifier. Damage just that frame; the live member must supply it.
    let tail = OpenOptions::new().read(true).write(true).open(&old[0]).unwrap();
    let at = 8192 + tidefs_canonical_frame::HEADER_BYTES as u64;
    let mut before = [0];
    tail.read_exact_at(&mut before, at).unwrap();
    tail.write_all_at(&[before[0] ^ 1], at).unwrap();
    direct.read_exact_at(&mut got.0, 0).unwrap();
    assert_eq!(got.0, data.0);
    tail.write_all_at(&before, at).unwrap();
    drop(tail);
    for value in 1..=6 {
        data.0.fill(value);
        direct.write_all_at(&data.0, 0).unwrap();
        direct.sync_all().unwrap();
        old = wait_replacement(&old);
        direct.read_exact_at(&mut got.0, 0).unwrap();
        assert_eq!(got.0, data.0);
    }
    // Retirement of the previous generation requires installation of the new one.
    for path in old {
        fs::remove_file(path).unwrap();
    }
    got.0.fill(0);
    direct.read_exact_at(&mut got.0, 0).unwrap();
    assert_eq!(got.0, data.0);
    data.0.fill(0x59);
    direct.write_all_at(&data.0, 0).unwrap();
    direct.sync_all().unwrap();
    drop(direct);
    drop(dev);
    stop_export(server);
    let mut text = String::new();
    File::open(log).unwrap().read_to_string(&mut text).unwrap();
    let counts = text
        .lines()
        .find(|line| line.starts_with("auxiliary pack reads="))
        .expect(&text);
    eprintln!("six same-fd overwrites: {counts}");
    let count = |key: &str| {
        counts
            .split_whitespace()
            .find_map(|s| s.strip_prefix(key))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    assert!(
        count("reads=") >= 24
            && count("fallbacks=") >= 5
            && count("retired=") >= 12
            && count("remote_verified_bytes=") == 0
            && count("remote_failures=") == 0
            && count("remote_retries=") == 0,
        "{counts}"
    );
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        reader
            .recover_pool(floor)
            .unwrap()
            .read_volume(VOL, 0, 12288)
            .unwrap(),
        data.0
    );
}

fn wait_for_pack_read(path: &Path, mut read: impl FnMut()) {
    // A complete name is not an installed map. At most one open of this
    // inode can still be the packer's own post-create readback. Observe
    // repeated reads on the actual device reaching that pack.
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&fd, path, WatchFlags::OPEN).unwrap();
    let mut buf = [std::mem::MaybeUninit::uninit(); 512];
    let mut events = inotify::Reader::new(&fd, &mut buf);
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut opens = 0;
    while opens < 2 {
        read();
        match events.next() {
            Ok(e) => {
                assert!(e.events().contains(inotify::ReadFlags::OPEN));
                opens += 1;
            }
            Err(rustix::io::Errno::WOULDBLOCK) => thread::sleep(Duration::from_millis(5)),
            Err(e) => panic!("initial pack observation: {e}"),
        }
        assert!(
            Instant::now() < deadline,
            "no verified device read reached initial pack"
        );
    }
}

#[path = "canonical_block/s3_mirror.rs"]
mod s3_mirror;

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn full_ublk_reclaims_in_background_while_the_same_direct_fd_stays_open() {
    full_ublk_reclaim(LocalPool::create_reclaimable);
}

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn replayable_ublk_reclaims_in_background_while_the_same_direct_fd_stays_open() {
    full_ublk_reclaim(LocalPool::create_replayable);
}

fn full_ublk_reclaim(
    create: fn(&Path, MemberIdentity, u64) -> Result<LocalPool, tidefs_local_member::Error>,
) {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 48 * 4096;
    let mut pool = create(&path, ID, size).unwrap();
    pool.create_volume(VOL, 8192).unwrap();
    pool.write_volume(VOL, 0, &[0xc7; 4096]).unwrap();
    let source = pool.write_volume(VOL, 4096, &[0x5a; 4096]).unwrap();
    drop(pool);
    // Capture before the export. No file description points at the old first
    // page during churn: only the lifecycle edge protects those payloads.
    let snap = [0xdd; 16];
    let tip =
        LocalPool::snapshot_volume_offline(&path, ID, source.generation.get(), VOL, snap).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = t.path().join("job.sock");
    let start = || {
        let mut cmd = export_command(&path, VOL, tip.generation.get(), None);
        cmd.arg("--job-socket").arg(&socket);
        cmd
    };
    let job = |action: &str, token: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["block", "reclaim", action, "--json", "--socket"])
            .arg(&socket);
        if let Some(token) = token {
            cmd.args(["--instance", token]);
        }
        cmd.output().unwrap()
    };
    let report = |action: &str, token: Option<&str>| {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let r = job(action, token);
            if r.status.success() {
                break serde_json::from_slice::<serde_json::Value>(&r.stdout).unwrap();
            }
            let err = String::from_utf8_lossy(&r.stderr);
            assert!(
                err.contains("live writer busy") && Instant::now() < until,
                "{err}"
            );
            thread::sleep(Duration::from_millis(5))
        }
    };
    let capture = |token: &str, g: u64| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([
                "block",
                "snapshot",
                &"ab".repeat(16),
                "--instance",
                token,
                "--expected-generation",
                &g.to_string(),
                "--json",
                "--socket",
            ])
            .arg(&socket)
            .output()
            .unwrap()
    };
    let refusal_is = |r: std::process::Output, msg: &str| {
        assert!(
            !r.status.success(),
            "unexpected capture success: {}",
            String::from_utf8_lossy(&r.stdout)
        );
        assert!(
            String::from_utf8_lossy(&r.stderr).contains(msg),
            "{}",
            String::from_utf8_lossy(&r.stderr)
        )
    };
    let before = fs::read(&path).unwrap();
    fs::write(&socket, b"occupied").unwrap();
    let refusal = start().output().unwrap();
    assert!(!refusal.status.success());
    assert_eq!(fs::read(&socket).unwrap(), b"occupied");
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::remove_file(&socket).unwrap();
    let (first, old_fd, _) = ublk::wait_for_export(Server(start().spawn().unwrap()));
    let old = report("status", None);
    drop(old_fd);
    stop_export(first);
    assert!(!socket.exists());
    let (server, dev, sys) = ublk::wait_for_export(Server(start().spawn().unwrap()));
    let st = report("status", None);
    let instance = st["instance"].as_str().unwrap();
    assert_ne!(old["instance"], st["instance"]);
    assert_eq!(st["owner_pid"], server.0.id());
    assert_eq!(st["pool_id"], "07".repeat(16));
    assert_eq!(st["member_id"], "08".repeat(16));
    assert_eq!(st["volume_id"], "04".repeat(16));
    let stale = job("pause", old["instance"].as_str());
    assert!(
        !stale.status.success()
            && String::from_utf8_lossy(&stale.stderr).contains("stale attachment")
    );
    assert_eq!(report("status", None)["paused"], false);
    assert_eq!(report("pause", Some(instance))["paused"], true);
    let mut held = true;
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    let mut seen = Page([0; 4096]);
    let mut recovered = 0;
    let mut captured = None;
    for value in 1..=64u8 {
        let page = Page([value; 4096]);
        let mut refused = false;
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            match direct.write_at(&page.0, 0) {
                Ok(4096) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => {
                    if held {
                        let st = report("status", None);
                        assert_eq!(st["state"], "pending");
                        assert_eq!(st["paused"], true);
                        assert_eq!(st["dispatches"], 0);
                        let canceled = report("cancel", Some(instance));
                        assert_eq!(canceled["state"], "idle");
                        assert_eq!(canceled["paused"], true);
                        assert_eq!(
                            direct.write_at(&page.0, 0).unwrap_err().raw_os_error(),
                            Some(libc::ENOSPC)
                        );
                        assert_eq!(report("status", None)["dispatches"], 0);
                        let st = report("cancel", Some(instance));
                        let g = st["generation"].as_u64().unwrap();
                        let full = fs::read(&path).unwrap();
                        refusal_is(
                            capture(old["instance"].as_str().unwrap(), g),
                            "stale attachment",
                        );
                        refusal_is(capture(instance, g - 1), "stale generation");
                        refusal_is(capture(instance, g), "not enough space");
                        let pending = report("status", None);
                        assert_eq!(pending["state"], "pending");
                        assert_eq!(pending["generation"], g);
                        assert_eq!(full, fs::read(&path).unwrap());
                        assert_eq!(report("resume", Some(instance))["paused"], false);
                        // The scanner must not replay capture; explicitly retry the exact cut.
                        let until = Instant::now() + Duration::from_secs(8);
                        loop {
                            let st = report("status", None);
                            assert_eq!(st["generation"], g);
                            if st["available_frames"].as_u64().unwrap() >= 2 {
                                break;
                            }
                            assert!(Instant::now() < until);
                            thread::sleep(Duration::from_millis(5))
                        }
                        let receipt = capture(instance, g);
                        assert!(
                            receipt.status.success(),
                            "{}",
                            String::from_utf8_lossy(&receipt.stderr)
                        );
                        let receipt: serde_json::Value =
                            serde_json::from_slice(&receipt.stdout).unwrap();
                        assert_eq!(receipt["captured_generation"], g);
                        assert_eq!(receipt["published_generation"], g + 1);
                        assert_eq!(receipt["snapshot_id"], "ab".repeat(16));
                        assert_eq!(receipt["root_digest"].as_str().unwrap().len(), 64);
                        refusal_is(capture(instance, g + 1), "already exists");
                        let last = if value == 1 { 0xc7 } else { value - 1 };
                        captured = Some((g, last));
                        held = false;
                    }
                    refused = true;
                    direct.read_exact_at(&mut seen.0, 0).unwrap();
                    assert_eq!(seen.0, [if value == 1 { 0xc7 } else { value - 1 }; 4096]);
                    assert!(Instant::now() < until, "no reclaim progress");
                    thread::sleep(Duration::from_millis(5));
                }
                other => panic!("unexpected write {other:?}"),
            }
        }
        direct.sync_all().unwrap();
        direct.read_exact_at(&mut seen.0, 0).unwrap();
        assert_eq!(seen.0, page.0);
        direct.read_exact_at(&mut seen.0, 4096).unwrap();
        assert_eq!(seen.0, [0x5a; 4096]);
        recovered += usize::from(refused);
    }
    let st = report("status", None);
    assert!(recovered >= 1 && sys.exists() && !held);
    assert!(st["dispatches"].as_u64().unwrap() > 1 && st["slots_examined"].as_u64().unwrap() > 16);
    assert_eq!(fs::metadata(&path).unwrap().len(), size);
    drop(direct);
    drop(dev);
    stop_export(server);
    assert!(!socket.exists());
    assert!(!job("status", None).status.success());
    let r = MemberReader::open(&path, ID).unwrap();
    let v = r.recover_pool(tip.generation.get()).unwrap();
    assert_eq!(
        v.stamp().generation.get(),
        tip.generation.get() + 2 + 64 + 1,
        "two takeovers, one live capture, no extra publication for reclaim or failed requests"
    );
    assert_eq!(v.read_volume(VOL, 0, 4096).unwrap(), [64; 4096]);
    assert_eq!(
        v.read_volume_snapshot(VOL, snap, 0, 4096).unwrap(),
        [0xc7; 4096]
    );
    assert_eq!(
        v.read_volume_snapshot(VOL, snap, 4096, 4096).unwrap(),
        [0x5a; 4096]
    );
    let (g, last) = captured.unwrap();
    let live_snap = [0xab; 16];
    assert!(v
        .volume_snapshots()
        .any(|(id, snap, captured, _)| id == VOL && snap == live_snap && captured.get() == g));
    assert_eq!(
        v.read_volume_snapshot(VOL, live_snap, 0, 4096).unwrap(),
        [last; 4096]
    );
    assert_eq!(
        v.read_volume_snapshot(VOL, live_snap, 4096, 4096).unwrap(),
        [0x5a; 4096]
    );
    eprintln!("live capture at full member: prior generation {g}, page byte {last}, two-frame transaction after explicit reclaim retry; same writer served through generation {}",v.stamp().generation);
    eprintln!("same O_DIRECT fd: 64 acknowledged writes, {recovered} ENOSPC episodes followed by client retry; untouched page and captured snapshot bytes intact");
}

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn bounded_reclaim_keeps_an_indexed_ublk_volume_writable_without_retry() {
    bounded_reclaim_reuses_indexed_volume(LocalPool::create_reclaimable, false);
}

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn bounded_reclaim_keeps_an_indexed_replayable_ublk_volume_writable_without_retry() {
    bounded_reclaim_reuses_indexed_volume(LocalPool::create_replayable, true);
}

fn bounded_reclaim_reuses_indexed_volume(
    create: fn(&Path, MemberIdentity, u64) -> Result<LocalPool, tidefs_local_member::Error>,
    write_through: bool,
) {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    const B: usize = 32768;
    const N: usize = 320;
    #[repr(align(4096))]
    struct Page([u8; B]);
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool = create(&path, ID, 4 * 1024 * 1024).unwrap();
    pool.create_volume(VOL, 8 * 1024 * 1024).unwrap();
    // Eight writes of 32 KiB create a map too large to fit one leaf.
    let seed = [0x73; B];
    for i in 0..8 {
        pool.write_volume(VOL, (i * B) as u64, &seed).unwrap();
    }
    let stamp = pool.view().unwrap().stamp();
    drop(pool);
    let snapshot = [0xad; 16];
    let tip = LocalPool::snapshot_volume_offline(&path, ID, stamp.generation.get(), VOL, snapshot)
        .unwrap();
    let (server, dev, sys) = attach(&path, tip.generation.get());
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    let before = flushes(&sys);
    let mut source = Page([0; B]);
    let mut expected = [0; 8];
    for i in 0..N {
        let slot = i % expected.len();
        let byte = (i % 251 + 1) as u8;
        source.0.fill(byte);
        assert_eq!(
            direct
                .write_at(&source.0, (slot * B) as u64)
                .unwrap_or_else(|e| panic!("write {i}: {e}")),
            B
        );
        direct.sync_all().unwrap();
        expected[slot] = byte;
    }
    if write_through {
        assert_eq!(flushes(&sys), before);
    } else {
        assert!(flushes(&sys) >= before + N as u64);
    }
    for (i, byte) in expected.into_iter().enumerate() {
        direct.read_exact_at(&mut source.0, (i * B) as u64).unwrap();
        assert_eq!(source.0, [byte; B]);
    }
    drop(direct);
    drop(dev);
    stop_export(server);
    let reader = MemberReader::open(&path, ID).unwrap();
    let generation = tip.generation.get() + 1 + N as u64;
    let view = reader.recover_pool(generation).unwrap();
    assert_eq!(view.stamp().generation.get(), generation);
    for (i, byte) in expected.into_iter().enumerate() {
        let offset = (i * B) as u64;
        assert_eq!(view.read_volume(VOL, offset, B).unwrap(), [byte; B]);
        assert_eq!(
            view.read_volume_snapshot(VOL, snapshot, offset, B).unwrap(),
            seed
        );
    }
    assert_eq!(
        view.read_volume(VOL, (8 * B) as u64, 4096).unwrap(),
        [0; 4096]
    );
}

#[path = "canonical_block/reuse_crash.rs"]
mod reuse_crash;

#[path = "canonical_block/authority_move.rs"]
mod authority_move;

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn block_flush_requires_the_predecessor_backup_even_after_a_clean_flush() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 48 * 4096;
    let mut pool = LocalPool::create_new(&path, ID, size).unwrap();
    let source = pool.create_volume(VOL, 128 * 1024).unwrap();
    drop(pool);
    let (server, dev, sys) = attach(&path, source.generation.get());
    let n = flushes(&sys);
    dev.sync_all().unwrap();
    assert!(flushes(&sys) > n);
    // Takeover left the selected source at the predecessor's parity. Damage its
    // backup in the test file without touching the live tip or making a write request.
    let at = (size - LABEL_AREA_BYTES + (1 + source.generation.get() % 2) * 4096) as usize;
    let before = fs::read(&path).unwrap();
    let mut damaged = before.clone();
    damaged[at..at + 4096].fill(0);
    assert_ne!(&before[at..at + 4096], &damaged[at..at + 4096]);
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(&damaged[at..at + 4096], at as u64)
        .unwrap();
    raw.sync_all().unwrap();
    assert_eq!(dev.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
    assert!(fs::read(&path).unwrap() == damaged);
    raw.write_all_at(&before[at..at + 4096], at as u64).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(dev.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
    drop(dev);
    drop(server);
    assert!(fs::read(&path).unwrap() == before);
}

#[test]
#[ignore = "requires isolated Linux ublk with local TMPDIR"]
fn unrelated_retained_data_failure_refuses_a_direct_write_before_staging() {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use tidefs_canonical_frame::MAX_PAYLOAD;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 96 * 4096).unwrap();
    pool.create_volume(VOL, 32 * 4096).unwrap();
    let marker = b"retained-data-write-damage";
    let mut body = vec![0x72; 17 * MAX_PAYLOAD];
    let index = 3 * MAX_PAYLOAD + 45;
    body[index..index + marker.len()].copy_from_slice(marker);
    let stamp = pool.write_volume(VOL, 0, &body).unwrap();
    drop(pool);
    let (server, dev, _) = attach(&path, stamp.generation.get());
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    direct.sync_all().unwrap();
    let image = fs::read(&path).unwrap();
    let mut matches = image
        .windows(marker.len())
        .enumerate()
        .filter(|(_, s)| *s == marker);
    let offset = matches.next().unwrap().0 as u64;
    assert!(matches.next().is_none());
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(b"!", offset).unwrap();
    raw.sync_all().unwrap();
    let error = direct.write_at(&Page([0xfa; 4096]).0, 0).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EIO));
    raw.write_all_at(&marker[..1], offset).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        direct.sync_all().unwrap_err().raw_os_error(),
        Some(libc::EIO)
    );
    drop(raw);
    drop(direct);
    drop(dev);
    drop(server);
    assert_eq!(
        fs::read(&path).unwrap(),
        image,
        "a failed walk must stage nothing"
    );
}

#[test]
#[ignore = "requires isolated Linux ublk with local TMPDIR"]
fn block_flush_rechecks_data_shared_by_both_roots_on_the_next_request() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut pool =
        LocalPool::create_reclaimable(&path, ID, 2 * LABEL_AREA_BYTES + 96 * 4096).unwrap();
    pool.create_volume(VOL, 16384).unwrap();
    let marker = b"one shared volume frame across adjacent roots";
    pool.write_volume(VOL, 0, marker).unwrap();
    let stamp = pool.write_volume(VOL, 8192, b"other frame").unwrap();
    drop(pool);
    let (mut server, dev, _) = attach(&path, stamp.generation.get());
    dev.sync_all().unwrap();
    let mut bytes = vec![0; marker.len()];
    dev.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(bytes, marker);
    let image = fs::read(&path).unwrap();
    let mut occurrences = image
        .windows(marker.len())
        .enumerate()
        .filter(|(_, s)| *s == marker);
    let (offset, _) = occurrences.next().unwrap();
    assert!(occurrences.next().is_none());
    let raw = OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(b"!", offset as u64).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(dev.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
    raw.write_all_at(marker, offset as u64).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(dev.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
    drop(dev);
    // An unclean final flush must also report failure at shutdown.
    let pid = server.0.id().to_string();
    assert!(Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert_eq!(status.code(), Some(1));
            break;
        }
        assert!(Instant::now() < deadline, "fenced shutdown did not finish");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fs::read(&path).unwrap(), image);
}

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn canonical_block_recovers_128_flushed_writes_beyond_one_map() {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let bytes = 8 * 1024 * 1024;
    let mut pool = LocalPool::create_new(&path, ID, 32 * 1024 * 1024).unwrap();
    let source = pool.create_volume(VOL, bytes).unwrap();
    drop(pool);
    let open_direct = |dev: &File| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
            .unwrap()
    };
    let (mut owner, dev, _) = attach(&path, source.generation.get());
    let direct = open_direct(&dev);
    let byte = |block| (block % 239 + 1) as u8;
    for i in 0..128 {
        let at = i * 4096;
        let page = Page([byte(i); 4096]);
        direct
            .write_all_at(&page.0, at)
            .unwrap_or_else(|e| panic!("write {}: {e}", i + 1));
        direct
            .sync_all()
            .unwrap_or_else(|e| panic!("flush {}: {e}", i + 1));
    }
    let sparse = bytes - 4096;
    direct.write_all_at(&Page([0xef; 4096]).0, sparse).unwrap();
    direct.sync_all().unwrap();
    // Kill while both descriptions are open, not via a final close flush.
    owner.0.kill().unwrap();
    assert_eq!(owner.0.wait().unwrap().signal(), Some(libc::SIGKILL));
    drop(direct);
    drop(dev);
    let member = MemberReader::open(&path, ID).unwrap();
    let view = member.recover_pool(source.generation.get() + 130).unwrap();
    let tip = view.stamp();
    assert_eq!(view.read_volume(VOL, 128 * 4096, 4096).unwrap(), [0; 4096]);
    drop(member);
    let (owner, dev, _) = attach(&path, tip.generation.get());
    let direct = open_direct(&dev);
    let mut page = Page([0; 4096]);
    for i in 0..128 {
        direct.read_exact_at(&mut page.0, i * 4096).unwrap();
        assert_eq!(page.0, [byte(i); 4096], "block {i}");
    }
    for (offset, fill) in [(128 * 4096, 0), (sparse - 4096, 0), (sparse, 0xef)] {
        direct.read_exact_at(&mut page.0, offset).unwrap();
        assert_eq!(page.0, [fill; 4096], "byte offset {offset}");
    }
    drop(direct);
    drop(dev);
    stop_export(owner);
}

#[test]
#[ignore = "requires isolated Linux ublk with local TMPDIR"]
fn range_reclaim_before_discard() {
    reclaim_range(libc::_IO(0x12, 119)); // BLKDISCARD
}

#[test]
#[ignore = "requires isolated Linux ublk with local TMPDIR"]
fn range_reclaim_before_zeroout() {
    reclaim_range(libc::_IO(0x12, 127)); // BLKZEROOUT
}

fn reclaim_range(request: libc::Ioctl) {
    use std::os::fd::AsRawFd;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 34 * FRAME_BYTES as u64;
    let mut pool = LocalPool::create_reclaimable(&path, ID, size).unwrap();
    pool.create_volume(VOL, 16384).unwrap();
    // Fill the append suffix, leaving obsolete versions outside both retained roots.
    let mut expected = [0u8; 3 * 4096];
    for value in 1..=4 {
        expected.fill(value);
        pool.write_volume(VOL, 0, &expected).unwrap();
    }
    let view = pool.view().unwrap();
    assert_eq!(view.remaining_append_bytes(), 0);
    let floor = view.stamp().generation.get();
    drop(pool);
    let (server, dev, _) = attach(&path, floor);
    let range = [4096u64, 4096];
    // SAFETY: both Linux block ioctls read two u64s from the live array; dev is
    // the writable disk whose identity was established by this export.
    let rc = unsafe { libc::ioctl(dev.as_raw_fd(), request, range.as_ptr()) };
    let result = if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    };
    if result.is_ok() {
        dev.sync_all().unwrap();
    }
    drop(dev);
    stop_export(server);
    result.expect("the first range request must reuse the obsolete slots without retry");
    expected[4096..8192].fill(0);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(floor + 2).unwrap();
    assert_eq!(view.stamp().generation.get(), floor + 2);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
}

#[test]
#[ignore = "requires a disposable isolated Linux guest with ublk and admitted local TMPDIR"]
fn canonical_integrity_refuses_a_live_block_writer_without_changing_custody() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    let tip = pool.create_volume(VOL, 16384).unwrap();
    drop(pool);
    let check = || {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([
                "pool",
                "integrity-check",
                &"07".repeat(16),
                "--canonical-member",
                &"08".repeat(16),
                "--json",
                "--devices",
            ])
            .arg(&member)
            .output()
            .unwrap()
    };
    let (writer, device, _) = attach(&member, tip.generation.get());
    let before = fs::read(&member).unwrap();
    let out = check();
    assert!(!out.status.success(), "{out:?}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["pass"], false);
    assert!(result["error"].as_str().unwrap().contains("MemberBusy"));
    assert!(result.get("root_digest").is_none());
    assert_eq!(fs::read(&member).unwrap(), before);
    device.write_all_at(&[0x5a; 4096], 0).unwrap();
    device.sync_all().unwrap();
    drop(device);
    stop_export(writer);
    let after = fs::read(&member).unwrap();
    let out = check();
    assert!(out.status.success(), "{out:?}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["pass"], true);
    assert_eq!(result["generation"], tip.generation.get() + 2);
    assert_eq!(fs::read(&member).unwrap(), after);
}

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn live_snapshot_receipt_pins_the_checkpoint_of_pending_ublk_writes() {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = t.path().join("job.sock");
    let mut pool = LocalPool::create_replayable(&path, ID, 4 << 20).unwrap();
    let tip = pool.create_volume(VOL, 8192).unwrap();
    drop(pool);
    let mut cmd = export_command(&path, VOL, tip.generation.get(), None);
    cmd.arg("--job-socket").arg(&socket);
    let (server, dev, _) = ublk::wait_for_export(Server(cmd.spawn().unwrap()));
    let status = || {
        let out = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["block", "reclaim", "status", "--json", "--socket"])
            .arg(&socket)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let original = status();
    let base = original["generation"].as_u64().unwrap();
    let token = original["instance"].as_str().unwrap();
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    direct.write_all_at(&Page([0x61; 4096]).0, 0).unwrap();
    assert_eq!(status()["generation"], base);
    let out = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "block",
            "snapshot",
            &"ab".repeat(16),
            "--instance",
            token,
            "--expected-generation",
            &base.to_string(),
            "--json",
            "--socket",
        ])
        .arg(&socket)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["captured_generation"], base + 1);
    assert_eq!(receipt["published_generation"], base + 2);
    direct.write_all_at(&Page([0x92; 4096]).0, 0).unwrap();
    let mut seen = Page([0; 4096]);
    direct.read_exact_at(&mut seen.0, 0).unwrap();
    assert_eq!(seen.0, [0x92; 4096]);
    drop(direct);
    drop(dev);
    stop_export(server);
    drop(tidefs_local_member::AttachedVolume::open(&path, ID, VOL, base + 2).unwrap());
    let r = MemberReader::open(&path, ID).unwrap();
    let v = r.recover_pool(base + 2).unwrap();
    assert_eq!(
        v.read_volume_snapshot(VOL, [0xab; 16], 0, 4096).unwrap(),
        [0x61; 4096]
    );
    assert_eq!(v.read_volume(VOL, 0, 4096).unwrap(), [0x92; 4096]);
}

#[test]
#[ignore = "requires isolated Linux ublk with O_DIRECT and local TMPDIR"]
fn bounded_reclaim_reuses_arena_frames_with_pending_intents_on_one_export() {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use tidefs_local_member::MemberReader;
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let member_len = 2 * LABEL_AREA_BYTES + 160 * 4096;
    let mut pool = LocalPool::create_replayable(&path, ID, member_len).unwrap();
    pool.create_volume(VOL, 1 << 20).unwrap();
    let seed = [0x73; 32768];
    for i in 0..8 {
        pool.write_volume(VOL, i * 32768, &seed).unwrap();
    }
    let base = pool.view().unwrap().stamp();
    drop(pool);
    let snap = [0xbe; 16];
    let tip =
        LocalPool::snapshot_volume_offline(&path, ID, base.generation.get(), VOL, snap).unwrap();
    let (server, dev, sys) = attach(&path, tip.generation.get());
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    let orig = fs::read(&path).unwrap();
    let mut expected = [0x73; 8];
    let mut observed = Page([0; 4096]);
    for i in 0..1600 {
        let slot = i % expected.len();
        let n = (i % 251 + 1) as u8;
        let addr = (slot * observed.0.len()) as u64;
        direct
            .write_at(&Page([n; 4096]).0, addr)
            .map(|w| assert_eq!(w, 4096))
            .unwrap_or_else(|e| panic!("write {i}: {e}"));
        direct.read_exact_at(&mut observed.0, addr).unwrap();
        assert_eq!(observed.0, [n; 4096]);
        expected[slot] = n;
    }
    assert!(sys.exists());
    let after = fs::read(&path).unwrap();
    assert_eq!(orig.len(), after.len());
    let start = LABEL_AREA_BYTES as usize;
    let end = after.len() - start;
    assert!(
        orig[start..end]
            .chunks_exact(4096)
            .zip(after[start..end].chunks_exact(4096))
            .any(|(old, new)| old != new && old.iter().any(|&b| b != 0)),
        "a preexisting arena allocation was never physically reused"
    );
    drop(direct);
    drop(dev);
    stop_export(server);
    drop(tidefs_local_member::AttachedVolume::open(&path, ID, VOL, tip.generation.get()).unwrap());
    let r = MemberReader::open(&path, ID).unwrap();
    let v = r.recover_pool(tip.generation.get()).unwrap();
    assert!(
        v.stamp().generation.get() < tip.generation.get() + 200,
        "workload took the full-root path instead of batching intents"
    );
    for (i, n) in expected.into_iter().enumerate() {
        assert_eq!(
            v.read_volume(VOL, (i * 4096) as u64, 4096).unwrap(),
            [n; 4096]
        );
        assert_eq!(
            v.read_volume_snapshot(VOL, snap, (i * 32768) as u64, seed.len())
                .unwrap(),
            seed
        );
    }
}

#[test]
#[ignore = "requires an isolated ublk guest and private /run"]
fn read_only_catalog_obeys_host_ram() {
    use std::os::unix::fs::OpenOptionsExt;
    use tidefs_cache_core::{PeerReadReservation, initialize_mounted_ram_slots, set_mounted_ram_slots};
    use tidefs_cache_core::governor::Governor;

    #[repr(align(4096))]
    struct Page([u8; 4096]);
    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(), Ok("1"));
    let member = Path::new("/member/catalog-ram");
    let mut pool = LocalPool::create_new(member, ID, 8 << 20).unwrap();
    pool.create_volume(VOL, 16384).unwrap();
    pool.create_volume(DatasetId([5; 16]), 16384).unwrap();
    let tip = pool.write_volume(VOL, 4096, &[0x34; 4096]).unwrap();
    drop(pool);
    let floor = tip.generation.get();
    let original = fs::read(member).unwrap();
    let slot = (1 + floor % 2) as usize * 4096;
    assert_eq!(&original[slot..slot + 8], b"TIDEROOT");
    let catalog = u64::from_le_bytes(original[slot + 136..slot + 144].try_into().unwrap());
    assert_eq!(&original[catalog as usize + 64..catalog as usize + 72], b"TIDELEAF");
    // Damage an unrelated catalog row, not the selected volume's row.
    let sibling_byte = catalog + 64 + 24 + 96 + 8;
    assert_eq!(original[sibling_byte as usize], 5);
    initialize_mounted_ram_slots(1).unwrap();

    for full in [true, false] {
        let whole = full.then(Governor::mounted_read_cache_on_host);
        if let Some(whole) = &whole {
            assert_eq!(whole.mounted_read_cache_host_status(), "reserved");
        }
        let mut cmd = export_command(member, VOL, floor, None);
        cmd.args(["--read-only", "--expected-root-digest", blake3::Hash::from_bytes(tip.digest).to_hex().as_str()]);
        let (server, dev, sys) = wait_for_device(Server(cmd.spawn().unwrap()), false);
        let block = OpenOptions::new().read(true).custom_flags(libc::O_DIRECT)
            .open(Path::new("/dev").join(sys.file_name().unwrap())).unwrap();
        drop(dev);
        assert_eq!(fs::read_to_string(sys.join("ro")).unwrap().trim(), "1");
        let seq = fs::read_to_string(sys.join("diskseq")).unwrap();
        let check = || {
            for (offset, fill) in [(0, 0), (4096, 0x34)] {
                let mut page = Page([0xff; 4096]);
                block.read_exact_at(&mut page.0, offset).unwrap();
                assert_eq!(page.0, [fill; 4096]);
            }
        };
        check();
        let raw = OpenOptions::new().write(true).open(member).unwrap();
        raw.write_all_at(&[0x85], sibling_byte).unwrap();
        raw.sync_all().unwrap();
        let errors = [0, 4096].map(|offset| block.read_at(&mut Page([0; 4096]).0, offset));
        raw.write_all_at(&[5], sibling_byte).unwrap();
        raw.sync_all().unwrap();
        for result in errors {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
        }
        check();
        assert_eq!(fs::read_to_string(sys.join("diskseq")).unwrap(), seq);
        drop(whole);
        if full {
            assert_eq!(set_mounted_ram_slots(1).unwrap(), 1);
        } else {
            assert!(!PeerReadReservation::on_host(ID.pool, VOL.0).permits_retention(),
                "read-only carrier retained no shared dataset cell");
            assert_eq!(set_mounted_ram_slots(1).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        }
        println!("CATALOG-RAM full={full}: exact bytes and holes, sibling damage refused, original device retained");
        drop(block);
        stop_export(server);
        assert_eq!(set_mounted_ram_slots(1).unwrap(), 1);
    }
    assert_eq!(fs::read(member).unwrap(), original);
}
