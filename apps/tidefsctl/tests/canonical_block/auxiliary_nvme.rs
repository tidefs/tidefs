// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{os::{fd::AsRawFd, unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt}}, process::Stdio};

#[repr(align(4096))]
struct Page([u8; 4096]);

fn exact(disk: &File, offset: u64, value: u8) {
    let mut page = Page([!value; 4096]);
    disk.read_exact_at(&mut page.0, offset).unwrap();
    assert_eq!(page.0, [value; 4096]);
}

fn direct(dev: &File, writable: bool) -> File {
    OpenOptions::new().read(true).write(writable).custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd())).unwrap()
}

#[test]
#[ignore = "requires the isolated two-boot pack-power auxiliary NVMe fixture"]
fn canonical_pack_survives_auxiliary_nvme_loss() {
    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(), Ok("1"));
    let member = Path::new("/member/aux-nvme.member");
    let namespace = Path::new("/dev/nvme0n1");
    let controller = Path::new("/sys/class/nvme/nvme0");
    if let Ok(pin) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        assert!(!namespace.exists() && !controller.exists());
        let before = fs::read(member).unwrap();
        let mut cmd = export_command(member, VOL, 0, None);
        cmd.args(["--read-only", "--expected-root-digest", &pin]);
        let (server, device, _) = wait_for_device(Server(cmd.spawn().unwrap()), false);
        let disk = direct(&device, false);
        exact(&disk, 0, 0x95);
        exact(&disk, 4096, 0x42);
        exact(&disk, 8192, 0);
        drop((disk, device));
        stop_export(server);
        assert_eq!(fs::read(member).unwrap(), before);
        println!("\nAUX-NVME-COLD {pin}");
        return;
    }

    // Only the ephemeral controller supplied by this fixture may be removed.
    let block = fs::metadata(namespace).unwrap();
    let tier = Path::new("/tier");
    assert!(block.file_type().is_block_device());
    assert_eq!(fs::read_to_string(controller.join("serial")).unwrap().trim(), "tidefs-aux-rehearsal");
    assert_eq!(fs::metadata(tier).unwrap().dev(), block.rdev());
    assert_ne!(fs::metadata(member.parent().unwrap()).unwrap().dev(), block.rdev());
    let remove = controller.join("device/remove");
    assert!(remove.exists());
    let packs = tier.join("packs");
    fs::create_dir(&packs).unwrap();
    let mut pool = LocalPool::create_new(member, ID, 2 * LABEL_AREA_BYTES + 160 * 4096).unwrap();
    pool.create_volume(VOL, 4 * 4096).unwrap();
    pool.write_volume(VOL, 0, &[0x21; 4096]).unwrap();
    let base = pool.write_volume(VOL, 4096, &[0x42; 4096]).unwrap();
    drop(pool);
    let log = Path::new("/member/aux-nvme-attach.log");
    let mut cmd = export_command(member, VOL, base.generation.get(), None);
    cmd.arg("--pack-copy-dir").arg(&packs).args(["--pack-bytes", "16384"])
        .stderr(Stdio::from(File::create(log).unwrap()));
    let (server, device, sys) = ublk::wait_for_export(Server(cmd.spawn().unwrap()));
    let disk = direct(&device, true);
    let seq = fs::read_to_string(sys.join("diskseq")).unwrap();
    let end = Instant::now() + Duration::from_secs(8);
    let pack = loop {
        if let Some(pack) = fs::read_dir(&packs).unwrap().map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|ext| ext == "tpack")) {
            break pack;
        }
        assert!(Instant::now() < end, "no sealed pack: {}", fs::read_to_string(log).unwrap());
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(fs::metadata(&pack).unwrap().dev(), block.rdev());
    wait_for_pack_read(&pack, || exact(&disk, 0, 0x21));
    // Leave an open pinned inode, but evict its verified data pages so no
    // pre-removal page-cache hit can stand in for the failed device.
    let pinned = File::open(&pack).unwrap();
    assert_eq!(unsafe { libc::posix_fadvise(pinned.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) }, 0);
    println!("\nAUX-NVME-PACK-VERIFIED");
    fs::write(remove, b"1\n").unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while namespace.exists() || controller.exists() {
        assert!(Instant::now() < end, "guest NVMe controller did not disappear");
        thread::sleep(Duration::from_millis(20));
    }
    let mut dead = Page([0; 4096]);
    let error = pinned.read_exact_at(&mut dead.0, 4096).expect_err("removed NVMe served the pack");
    assert_eq!(error.raw_os_error(), Some(libc::EIO));
    println!("\nAUX-NVME-REMOVED-EIO");
    exact(&disk, 0, 0x21);
    exact(&disk, 4096, 0x42);
    exact(&disk, 8192, 0);
    disk.write_all_at(&Page([0x95; 4096]).0, 0).unwrap();
    disk.sync_all().unwrap();
    exact(&disk, 0, 0x95);
    assert_eq!(fs::read_to_string(sys.join("diskseq")).unwrap(), seq);
    drop((disk, device, pinned));
    stop_export(server);
    let report = fs::read_to_string(log).unwrap();
    let counters = report.lines().find(|line| line.starts_with("auxiliary pack reads=")).expect(&report);
    let mut counts = counters.split_whitespace().skip(2);
    for key in ["reads=", "fallbacks="] {
        assert!(counts.next().unwrap().strip_prefix(key).unwrap().parse::<u64>().unwrap() > 0, "{report}");
    }
    println!("{counters}");
    let status = offline_status(member, base.generation.get() + 1);
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    println!("\nAUX-NVME-MEMBER {}", status["root_digest"].as_str().unwrap());
}
