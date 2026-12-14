// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{os::fd::AsRawFd, os::unix::fs::OpenOptionsExt};

#[repr(align(4096))]
struct Page([u8; 4096]);

fn direct(dev: &File) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap()
}
use tidefs_local_member::{Error, MemberReader};

fn native_load(member: &File, digest: &str, writable: bool) -> std::io::Result<()> {
    let cmdline = std::ffi::CString::new(format!(
        "canonical_member_fd={} canonical_writable={} canonical_spec={}/{}/{}/{digest}",
        member.as_raw_fd(),
        u8::from(writable),
        "07".repeat(16),
        "08".repeat(16),
        "04".repeat(16),
    ))
    .unwrap();
    let module = File::open("/block.ko").unwrap();
    // SAFETY: the module fd and NUL-terminated arguments remain live through load.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_finit_module,
            module.as_raw_fd(),
            cmdline.as_ptr(),
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn assert_native_refusal(member: &File, digest: &str, writable: bool, errno: i32) {
    assert_eq!(
        native_load(member, digest, writable)
            .unwrap_err()
            .raw_os_error(),
        Some(errno)
    );
    assert!(!Path::new("/sys/class/block/tidefs").exists());
}

#[test]
#[ignore = "isolated nested VM created by validation/pack-power/run.py --replayable"]
fn acknowledged_block_write() {
    let point = std::env::var("TIDEFS_TEST_PACK_POWER").unwrap();
    let media = point.strip_prefix("replayable-media-");
    let redo = point.strip_prefix("replayable-redo-");
    let intent_read = point.strip_prefix("replayable-intent-read-");
    let final_flush = redo.and_then(|fault| fault.strip_prefix("flush-"));
    let pending_flush = final_flush.and_then(|fault| fault.strip_prefix("pending-"));
    let fold = redo.and_then(|fault| fault.strip_prefix("fold-"));
    let append = fold.is_some_and(|mode| mode.starts_with("append-"));
    let (fold_full, fold_fault) = match fold {
        Some("wide-prior" | "append-prior" | "append-tip") => (false, true),
        Some("wide-healthy" | "append-healthy") => (false, false),
        Some("full-prior") => (true, true),
        Some("full-healthy") => (true, false),
        None => (false, false),
        Some(other) => panic!("unknown foreground fold fixture: {other}"),
    };
    let pending = final_flush.is_some_and(|s| s.starts_with("pending-")) || fold.is_some();
    let needs_replay = pending_flush == Some("prior") || fold_fault || append;
    let retained_fault = matches!(final_flush, Some("tip" | "prior" | "pending-prior"));
    assert!(
        media.is_some()
            || redo.is_some()
            || intent_read.is_some()
            || matches!(
                point.as_str(),
                "replayable"
                    | "replayable-native"
                    | "replayable-before"
                    | "replayable-partial"
                    | "replayable-store-error"
                    | "replayable-prefix"
                    | "replayable-checkpoint"
                    | "replayable-wide-checkpoint"
                    | "replayable-checkpoint-error"
                    | "replayable-primary-order"
            )
    );
    let store_error = point == "replayable-store-error";
    let prefix = point == "replayable-prefix";
    let native = point == "replayable-native";
    let wide = point == "replayable-wide-checkpoint";
    let seal_error = point == "replayable-checkpoint-error";
    let primary_order = point == "replayable-primary-order";
    let checkpoint = wide || seal_error || primary_order || point == "replayable-checkpoint";
    let preack = matches!(point.as_str(), "replayable-before" | "replayable-partial");
    let member = Path::new("/member/replayable");
    const MEMBER_BYTES: u64 = 8388608;
    let snapshot = [11; 16];
    let old = [0x5a; 4096];
    let new = [0xa7; 4096];
    let pending_page = [0xc4; 4096];
    let fold_page = [0xd3; 4096];
    let fold_offset = 16384;
    let want = if preack {
        old
    } else if seal_error {
        [0xef; 4096]
    } else {
        new
    };
    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        if primary_order {
            let raw = File::open(member).unwrap();
            let end = MEMBER_BYTES - LABEL_AREA_BYTES;
            let hash = |bytes: &[u8]| *blake3::hash(bytes).as_bytes();
            let mut observed = None;
            for slot in 0..tidefs_canonical_frame::redo_layout::SLOTS {
                let at = tidefs_canonical_frame::redo_layout::slot_start(slot);
                let mut primary = [0; 4096];
                let mut backup = [0; 4096];
                raw.read_exact_at(&mut primary, at).unwrap();
                let Some((desc, exact)) = tidefs_canonical_frame::redo_wire::decode(
                    &primary, &mut backup, ID, end, at, hash,
                ).unwrap() else {
                    continue;
                };
                if blake3::Hash::from_bytes(desc.parent).to_hex().as_str() != digest {
                    continue;
                }
                raw.read_exact_at(&mut backup, end + at).unwrap();
                let mut arena_complete = true;
                let mut backup_complete = primary == backup;
                for (i, (frame, expected)) in tidefs_canonical_frame::redo_wire::rows(&primary).unwrap().enumerate() {
                    let mut row = [0; 4096];
                    raw.read_exact_at(&mut row, frame).unwrap();
                    arena_complete &= hash(&row).as_slice() == expected;
                    raw.read_exact_at(&mut row, end + at + (i as u64 + 1) * 4096).unwrap();
                    backup_complete &= hash(&row).as_slice() == expected;
                }
                assert!(observed
                    .replace((desc.generation, exact, arena_complete, backup_complete))
                    .is_none());
                println!("\nCOLD-PRIMARY-ORDER generation={} arena={arena_complete} backup={backup_complete}", desc.generation);
            }
            let (generation, exact, arena_complete, backup_complete) =
                observed.expect("the submitted primary survived the cut");
            if matches!(MemberReader::open(member, ID).unwrap().recover_root(0), Err(Error::InvalidRoot)) {
                let before = fs::read(member).unwrap();
                expect_refused(export_command(member, VOL, 0, None), "InvalidRoot");
                assert!(fs::read(member).unwrap() == before);
                panic!("the unacknowledged primary blocked the acknowledged prefix");
            }
            assert!(arena_complete && backup_complete, "the prepare barrier must seal both bodies");
            let mut export = export_command(member, VOL, 0, None);
            export.args(["--expected-root-digest", &blake3::Hash::from_bytes(exact).to_hex()]);
            let (server, dev, _) = ublk::wait_for_export(Server(export.spawn().unwrap()));
            let io = direct(&dev);
            let mut page = Page([0; 4096]);
            for at in (0..65536).step_by(4096) {
                io.read_exact_at(&mut page.0, at).unwrap();
                assert_eq!(page.0, if at == 0 { [0xef; 4096] } else { [0; 4096] });
            }
            io.write_all_at(&Page(new).0, 4096).unwrap();
            io.sync_all().unwrap();
            drop(io);
            drop(dev);
            stop_export(server);
            let reader = MemberReader::open(member, ID).unwrap();
            let view = reader.recover_pool(0).unwrap();
            let mut full = vec![0; 65536];
            full[..4096].copy_from_slice(&old);
            assert_eq!(view.read_volume_snapshot(VOL, snapshot, 0, full.len()).unwrap(), full);
            full[..4096].fill(0xef);
            full[4096..8192].copy_from_slice(&new);
            assert_eq!(view.read_volume(VOL, 0, full.len()).unwrap(), full);
            println!("\nCOLD-CHECKED {point} generation={generation} live-and-snapshot=65536");
            return;
        }
        if native {
            let before = blake3::hash(&fs::read(member).unwrap());
            assert_native_refusal(&File::open(member).unwrap(), &digest, false, libc::EUCLEAN);
            assert_eq!(blake3::hash(&fs::read(member).unwrap()), before);
            println!("\nNATIVE-REFUSED-PENDING {digest}");
        }
        let reader = MemberReader::open(member, ID).unwrap();
        let expected = if preack || seal_error || (redo.is_some() && !needs_replay) {
            let view = reader.recover_pool(0).unwrap();
            assert_eq!(
                blake3::Hash::from_bytes(view.stamp().digest)
                    .to_hex()
                    .as_str(),
                digest
            );
            assert_eq!(view.read_volume(VOL, 0, old.len()).unwrap(), want);
            if seal_error {
                assert_eq!(view.read_volume(VOL, 4096, old.len()).unwrap(), want);
                assert_eq!(view.missing_root_copies(), Some(1));
                println!("\nCOLD-SELECTED-SOLE-REDO {digest}");
            }
            view.stamp().generation.get()
        } else {
            assert!(matches!(
                reader.recover_pool(0),
                Err(Error::VolumeIntentNeedsReplay)
            ));
            0
        };
        let base = reader.recover_root(0).unwrap().stamp;
        drop(reader);
        let mut export = export_command(member, VOL, expected, None);
        export.args(["--expected-root-digest", &digest]);
        let mut redo_repair = None;
        if let Some(fault) = redo.and_then(|s| s.strip_prefix("header-")) {
            let rel = tidefs_canonical_frame::redo_layout::relative(base.generation);
            let backup = MEMBER_BYTES - LABEL_AREA_BYTES + rel;
            let at = match fault {
                "backup" => backup,
                "other" => tidefs_canonical_frame::redo_layout::relative(
                    base.generation.checked_add(1).unwrap(),
                ),
                _ => rel,
            };
            let raw = OpenOptions::new().read(true).write(true).open(member).unwrap();
            let mut first = [0; 4096];
            let mut second = [0; 4096];
            raw.read_exact_at(&mut first, rel).unwrap();
            raw.read_exact_at(&mut second, backup).unwrap();
            assert_eq!(first, second);
            let (desc, exact) = tidefs_canonical_frame::redo_wire::decode(
                &first, &mut second, ID, MEMBER_BYTES - LABEL_AREA_BYTES, rel,
                |bytes: &[u8]| *blake3::hash(bytes).as_bytes(),
            ).unwrap().unwrap();
            assert_eq!(exact, base.digest);
            let inject = |cmd: &mut Command| {
                cmd.env("LD_PRELOAD", "/cut-before-seal.so")
                    .env("TIDEFS_TEST_REDO_ARENA_EIO", at.to_string());
                if fault == "both" {
                    cmd.env("TIDEFS_TEST_REDO_BACKUP_EIO", backup.to_string());
                }
            };
            inject(&mut export);
            if fault == "other" {
                let before = fs::read(member).unwrap();
                expect_refused(export, "Input/output error");
                assert!(fs::read(member).unwrap() == before);
                println!("\nCOLD-CHECKED {point} refused generation={}", base.generation);
                return;
            }
            raw.write_all_at(&[0; 4096], at).unwrap();
            raw.sync_all().unwrap();
            let before = fs::read(member).unwrap();
            if fault == "both" {
                expect_refused(export, "Input/output error");
                assert!(fs::read(member).unwrap() == before);
                println!("\nCOLD-CHECKED {point} refused generation={}", base.generation);
                return;
            }
            let mut unpinned = export_command(member, VOL, expected, None);
            inject(&mut unpinned);
            expect_refused(unpinned, "Input/output error");
            let mut stale = export_command(member, VOL, expected - 1, None);
            stale.args([
                "--expected-root-digest",
                &blake3::Hash::from_bytes(desc.parent).to_hex(),
            ]);
            inject(&mut stale);
            expect_refused(stale, "Input/output error");
            assert!(fs::read(member).unwrap() == before);
            redo_repair = Some((raw, at, first));
        } else if append && fold_fault {
            let g = base.generation.get() - u64::from(fold == Some("append-prior"));
            let rel = tidefs_canonical_frame::redo_layout::relative(std::num::NonZeroU64::new(g).unwrap());
            let backup = MEMBER_BYTES - LABEL_AREA_BYTES + rel;
            let raw = File::open(member).unwrap();
            let mut primary = [0; 4096];
            raw.read_exact_at(&mut primary, rel).unwrap();
            let (arena, digest) = tidefs_canonical_frame::redo_wire::rows(&primary).unwrap().next().unwrap();
            let mut original = [0; 4096];
            raw.read_exact_at(&mut original, arena).unwrap();
            assert_eq!(blake3::hash(&original).as_bytes(), digest);
            let mut damaged = [1; 4096];
            raw.read_exact_at(&mut damaged, backup + 4096).unwrap();
            assert_eq!(damaged, [0; 4096]);
            redo_repair = Some((raw, backup + 4096, original));
        } else if let Some(side) = redo.filter(|_| final_flush.is_none() && fold.is_none()) {
            let age = match side {
                "expired" => 2,
                "prior" => 1,
                _ => 0,
            };
            let target = std::num::NonZeroU64::new(base.generation.get() - age).unwrap();
            let rel = tidefs_canonical_frame::redo_layout::relative(target);
            let backup = MEMBER_BYTES - LABEL_AREA_BYTES + rel;
            let raw = OpenOptions::new().read(true).write(true).open(member).unwrap();
            let mut first = [0; 4096];
            let mut second = [0; 4096];
            raw.read_exact_at(&mut first, rel).unwrap();
            raw.read_exact_at(&mut second, backup).unwrap();
            assert_eq!(first, second);
            let (desc, exact) = tidefs_canonical_frame::redo_wire::decode(
                &first, &mut second, ID, MEMBER_BYTES - LABEL_AREA_BYTES, rel,
                &|bytes: &[u8]| *blake3::hash(bytes).as_bytes(),
            ).unwrap().unwrap();
            assert_eq!(desc.generation, target);
            if age == 0 {
                assert_eq!(exact, base.digest);
            }
            let row = tidefs_canonical_frame::redo_wire::rows(&first).unwrap()
                .position(|(at, digest)| at == desc.refs[0].offset && digest == desc.refs[0].digest)
                .expect("the checkpoint sealed the new catalog");
            let arena = desc.refs[0].offset;
            let body = backup + 4096;
            let mirror_row = body + row as u64 * 4096;
            let mut kept = [0; 4096];
            raw.read_exact_at(&mut kept, mirror_row).unwrap();
            assert_eq!(blake3::hash(&kept).as_bytes(), &desc.refs[0].digest);
            if matches!(side, "sealed-loss" | "primary-loss") {
                // Retain the authenticated primary header after the ack.
                // Make neither copy usable without injecting a read error.
                let lost = if side == "primary-loss" { backup } else { mirror_row };
                for at in [arena, lost] {
                    raw.write_all_at(&[0; 4096], at).unwrap();
                }
                raw.sync_all().unwrap();
                let before = fs::read(member).unwrap();
                expect_refused(export_command(member, VOL, 0, None), "InvalidRoot");
                let mut read_only = export_command(member, VOL, 0, None);
                read_only.arg("--read-only");
                expect_refused(read_only, "InvalidRoot");
                assert!(fs::read(member).unwrap() == before);
                println!("\nCOLD-CHECKED {point} refused generation={}", base.generation);
                return;
            }
            let inject = |cmd: &mut Command| {
                cmd.env("LD_PRELOAD", "/cut-before-seal.so");
                if matches!(side, "arena" | "both" | "expired" | "prior") {
                    cmd.env("TIDEFS_TEST_REDO_ARENA_EIO", arena.to_string());
                }
                if matches!(side, "backup" | "both" | "expired" | "prior") {
                    cmd.env("TIDEFS_TEST_REDO_BACKUP_EIO", body.to_string());
                }
            };
            inject(&mut export);
            if matches!(side, "both" | "prior") {
                let before = fs::read(member).unwrap();
                expect_refused(export, "Input/output error");
                assert_eq!(fs::read(member).unwrap(), before);
                println!("\nCOLD-CHECKED {point} refused generation={}", base.generation);
                return;
            }
            if side == "expired" {
                let before = fs::read(member).unwrap();
                let mut read_only = export_command(member, VOL, expected, None);
                read_only.arg("--read-only");
                inject(&mut read_only);
                let (server, dev, _) = ublk::wait_for_export(Server(read_only.spawn().unwrap()));
                let io = direct(&dev);
                let mut output = Page([0; 4096]);
                for at in (0..65536).step_by(4096) {
                    io.read_exact_at(&mut output.0, at).unwrap();
                    assert_eq!(output.0, if at < 8192 { want } else { [0; 4096] });
                }
                drop(io);
                drop(dev);
                stop_export(server);
                assert_eq!(fs::read(member).unwrap(), before);
            } else {
                let damaged = if side == "arena" { arena } else { mirror_row };
                raw.write_all_at(&[0; 4096], damaged).unwrap();
                raw.sync_all().unwrap();
                redo_repair = Some((raw, damaged, kept));
            }
        }
        let mut repaired = None;
        if let Some(side) = media {
            let rel = tidefs_canonical_frame::intent_wire::position(
                base.generation.get(),
                usize::from(side == "vacant"),
            );
            let backup = MEMBER_BYTES - LABEL_AREA_BYTES + rel;
            let at = if side == "backup" { backup } else { rel };
            export
                .env("LD_PRELOAD", "/cut-before-seal.so")
                .env("TIDEFS_TEST_INTENT_READ_EIO", at.to_string());
            if side == "both" {
                export.env("TIDEFS_TEST_SECOND_READ_EIO", backup.to_string());
            }
            if side == "permanent" {
                export.env("TIDEFS_TEST_PERMANENT_READ_EIO", "1");
            }
            let raw = OpenOptions::new().read(true).write(true).open(member).unwrap();
            if matches!(side, "primary" | "backup" | "permanent") {
                let mut mate = [0; 8192];
                raw.read_exact_at(&mut mate, if at == rel { backup } else { rel })
                    .unwrap();
                assert_eq!(&mate[..8], b"TIDEVINT");
                raw.write_all_at(&[0; 8192], at).unwrap();
                raw.sync_all().unwrap();
                repaired = Some((raw, at, mate));
            }
            if matches!(side, "both" | "permanent" | "vacant") {
                let before = fs::read(member).unwrap();
                expect_refused(export, "Input/output error");
                if side == "permanent" {
                    // The repair store may pass, but without readback no
                    // root, allocator or other intent may have changed.
                    let (_, at, mate) = repaired.take().unwrap();
                    let mut only_repair = before.clone();
                    only_repair[at as usize..at as usize + mate.len()].copy_from_slice(&mate);
                    assert_eq!(fs::read(member).unwrap(), only_repair);
                } else {
                    assert_eq!(fs::read(member).unwrap(), before);
                }
                println!(
                    "\nCOLD-CHECKED {point} refused generation={} digest={digest}",
                    base.generation
                );
                return;
            }
        }
        if final_flush.is_some() || fold.is_some() {
            let reader = MemberReader::open(member, ID).unwrap();
            if needs_replay {
                assert_eq!(blake3::Hash::from_bytes(base.digest).to_hex().as_str(), digest);
                assert!(matches!(reader.recover_pool(0), Err(Error::VolumeIntentNeedsReplay)));
            } else {
                let view = reader.recover_pool(0).unwrap();
                assert_eq!(view.stamp(), base);
                assert_eq!(view.missing_root_copies(), Some(u8::from(retained_fault)));
            }
        }
        let (server, dev, _) = ublk::wait_for_export(Server(export.spawn().unwrap()));
        if let Some((raw, at, exact)) = redo_repair {
            let mut observed = [0; 4096];
            raw.read_exact_at(&mut observed, at).unwrap();
            assert_eq!(observed, exact);
            println!("COLD-REPAIRED-REDO {at}");
        }
        if let Some((raw, at, mate)) = repaired {
            let mut observed = [0; 8192];
            raw.read_exact_at(&mut observed, at).unwrap();
            assert_eq!(observed, mate);
            println!("COLD-REPAIRED-INTENT {at}");
        }
        let io = direct(&dev);
        let mut output = Page([0; 4096]);
        io.read_exact_at(&mut output.0, 0).unwrap();
        assert_eq!(output.0, want);
        if seal_error || redo.is_some() {
            io.read_exact_at(&mut output.0, 4096).unwrap();
            assert_eq!(output.0, want);
            io.read_exact_at(&mut output.0, 8192).unwrap();
            assert_eq!(output.0, if pending { pending_page } else { [0; 4096] });
        }
        if fold.is_some() {
            let mut exact = vec![0; 65536];
            exact[..4096].copy_from_slice(&want);
            exact[4096..8192].copy_from_slice(&want);
            exact[8192..12288].copy_from_slice(&pending_page);
            if !fold_fault {
                let at = fold_offset as usize;
                let len = if fold_full || append { 4096 } else { 8192 };
                exact[at..at + len].fill(fold_page[0]);
            }
            let mut actual = Page([0; 4096]);
            for (p, bytes) in exact.chunks_exact(4096).enumerate() {
                io.read_exact_at(&mut actual.0, p as u64 * 4096).unwrap();
                assert_eq!(actual.0, bytes);
            }
        }
        if wide || store_error || prefix {
            io.read_exact_at(&mut output.0, 4096).unwrap();
            assert_eq!(output.0, [0; 4096]);
        }
        assert_eq!(io.write_at(&Page(old).0, 4096).unwrap(), old.len());
        io.sync_all().unwrap();
        drop(io);
        drop(dev);
        stop_export(server);
        let reader = MemberReader::open(member, ID).unwrap();
        let view = reader.recover_pool(0).unwrap();
        assert_eq!(view.read_volume(VOL, 0, old.len()).unwrap(), want);
        assert_eq!(view.read_volume(VOL, 4096, old.len()).unwrap(), old);
        let recovered = view.stamp().generation.get();
        if native {
            let tip = blake3::Hash::from_bytes(view.stamp().digest)
                .to_hex()
                .to_string();
            assert_ne!(tip, digest);
            drop(reader);
            let before = blake3::hash(&fs::read(member).unwrap());
            assert_native_refusal(&File::open(member).unwrap(), &digest, false, libc::ESTALE);
            assert_native_refusal(&File::open(member).unwrap(), &tip, true, libc::EOPNOTSUPP);
            native_load(&File::open(member).unwrap(), &tip, false).unwrap();
            assert_eq!(
                fs::read_to_string("/sys/class/block/tidefs/ro")
                    .unwrap()
                    .trim(),
                "1"
            );
            assert_eq!(
                fs::read_to_string("/sys/class/block/tidefs/size")
                    .unwrap()
                    .trim(),
                "128"
            );
            let disk = File::open("/dev/tidefs").unwrap();
            for (offset, expected) in [(0, want), (4096, old), (8192, [0; 4096])] {
                disk.read_exact_at(&mut output.0, offset).unwrap();
                assert_eq!(output.0, expected);
            }
            drop(disk);
            assert!(Command::new("/bin/busybox")
                .args(["rmmod", "tidefs_block_kmod"])
                .status()
                .unwrap()
                .success());
            assert_eq!(blake3::hash(&fs::read(member).unwrap()), before);
            println!("NATIVE-READ-RECOVERED {tip}");
        } else {
            assert_eq!(
                view.read_volume_snapshot(VOL, snapshot, 0, old.len())
                    .unwrap(),
                old
            );
            if redo == Some("expired")
                || final_flush.is_some()
                || fold.is_some()
                || intent_read.is_some()
            {
                let mut exact = vec![0; 65536];
                exact[..4096].copy_from_slice(&old);
                assert_eq!(
                    view.read_volume_snapshot(VOL, snapshot, 0, exact.len()).unwrap(),
                    exact
                );
                exact[..4096].copy_from_slice(&want);
                exact[4096..8192].copy_from_slice(&old);
                if pending || intent_read.is_some() {
                    exact[8192..12288].copy_from_slice(&pending_page);
                }
                if fold.is_some() && !fold_fault {
                    let at = fold_offset as usize;
                    let len = if fold_full || append { 4096 } else { 8192 };
                    exact[at..at + len].fill(fold_page[0]);
                }
                assert_eq!(view.read_volume(VOL, 0, exact.len()).unwrap(), exact);
            }
        }
        println!(
            "COLD-CHECKED {point} generation={} digest={digest}",
            recovered
        );
        return;
    }
    let mut create = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    let created = create
        .args([
            "pool",
            "create",
            &"07".repeat(16),
            "--devices",
            member.to_str().unwrap(),
            "--canonical-member",
            &"08".repeat(16),
            "--member-bytes",
            "8388608",
            "--file-devices",
            "--replayable",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(String::from_utf8_lossy(&created.stdout).contains("canonical-member-replayable"));
    let mut pool = LocalPool::import(member, ID, 0).unwrap();
    pool.create_volume(VOL, 65536).unwrap();
    let before = pool.write_volume(VOL, 0, &old).unwrap();
    drop(pool);
    let before = if native {
        before
    } else {
        LocalPool::snapshot_volume_offline(member, ID, before.generation.get(), VOL, snapshot)
            .unwrap()
    };
    let generation = before.generation.get() + 1; // write must not advance the exact base
    let rel = |g| (3 + 51 * (g % 3)) * 4096;
    if primary_order {
        // Materialize the exact reserved primary sector for the guest-only
        // FIEMAP write. Do not change any TideFS bytes or allocation metadata.
        let at = rel(generation + 1);
        let raw = OpenOptions::new().read(true).write(true).open(member).unwrap();
        let mut bytes = [0; 4096];
        raw.read_exact_at(&mut bytes, at).unwrap();
        raw.write_all_at(&bytes, at).unwrap();
        raw.sync_all().unwrap();
    }
    let raw = File::open(member).unwrap();
    let exact = |generation, mirror| {
        let mut sector = [0; 4096];
        raw.read_exact_at(&mut sector, mirror + rel(generation))
            .unwrap();
        assert_eq!(
            u64::from_le_bytes(sector[56..64].try_into().unwrap()),
            generation
        );
        sector[328..4064].fill(0); // recover the exact ordinary descriptor body
        blake3::hash(&sector[..4064]).to_hex().to_string()
    };
    if preack || checkpoint || store_error {
        // Takeover itself has not happened yet. Its descriptor digest is
        // known after attach. The interposer receives that digest via a
        // guest-local file populated before submitting the real block write.
        let mut export = export_command(member, VOL, before.generation.get(), None);
        let (server, dev, _) = ublk::wait_for_export(Server(
            export
                .env("LD_PRELOAD", "/cut-before-seal.so")
                .env("TIDEFS_TEST_CUT_POINT", &point)
                .env("TIDEFS_TEST_CUT_SEAL", {
                    let offset = if checkpoint {
                        rel(generation + 1)
                    } else {
                        (156 + 48 * (generation % 2)) * 4096
                    };
                    let copy = if store_error || seal_error || primary_order {
                        0
                    } else {
                        MEMBER_BYTES - LABEL_AREA_BYTES
                    };
                    (copy + offset).to_string()
                })
                .spawn()
                .unwrap(),
        ));
        fs::write("/run/replayable-cut-prior", exact(generation, 0)).unwrap();
        let io = direct(&dev);
        if wide || seal_error {
            assert_eq!(io.write_at(&Page(new).0, 0).unwrap(), new.len());
            // The one mixed successor overwrites the acknowledged block and
            // a hole. An incomplete seal must not expose either change.
            #[repr(align(4096))]
            struct Wide([u8; 8192]);
            let result = io.write_at(&Wide([0xef; 8192]).0, 0);
            if !seal_error {
                panic!("mixed checkpoint unexpectedly completed before the cut: {result:?}");
            }
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
            assert_eq!(
                io.write_at(&Page(old).0, 8192).unwrap_err().raw_os_error(),
                Some(libc::EIO)
            );
            let mut primary = [0; 4096];
            raw.read_exact_at(&mut primary, rel(generation + 1))
                .unwrap();
            assert_ne!(
                u64::from_le_bytes(primary[56..64].try_into().unwrap()),
                generation + 1
            );
            let tip = exact(generation + 1, MEMBER_BYTES - LABEL_AREA_BYTES);
            println!("LIVE-CHECKPOINT-FENCED");
            println!("POWER-CUT {point} {tip}");
            loop {
                thread::park();
            }
        }
        if checkpoint {
            for i in 0..24 {
                let mut bytes = new;
                bytes[0] = if i == 23 { new[0] } else { i as u8 };
                assert_eq!(io.write_at(&Page(bytes).0, 0).unwrap(), bytes.len());
            }
            // Make the last request observably different from every acknowledged intent.
            let result = io.write_at(&Page([0xef; 4096]).0, 0);
            panic!("checkpoint unexpectedly completed before the cut: {result:?}");
        }
        if store_error {
            assert_eq!(
                io.write_at(&Page(new).0, 0).unwrap_err().raw_os_error(),
                Some(libc::EIO)
            );
            // No second attempt should reach the first slot or publish to a
            // second slot after the uncertain write.
            assert_eq!(
                io.write_at(&Page([0xef; 4096]).0, 4096)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EIO)
            );
            let at = (156 + 48 * (generation % 2)) * 4096;
            let mut first = [0; 4096];
            raw.read_exact_at(&mut first, at).unwrap();
            assert_ne!(&first[..8], b"TIDEVINT");
            raw.read_exact_at(&mut first, MEMBER_BYTES - LABEL_AREA_BYTES + at)
                .unwrap();
            assert_eq!(&first[..8], b"TIDEVINT");
            println!("LIVE-INTENT-FENCED");
            println!("POWER-CUT {point} {}", exact(generation, 0));
            loop {
                thread::park();
            }
        }
        // If the request returns, the cut missed the real publication.
        let result = io.write_at(&Page(new).0, 0);
        drop(server);
        panic!("write unexpectedly completed before the cut: {result:?}");
    }
    let log = Path::new("/run/replayable-flush.log");
    let (server, dev, sys) = if final_flush.is_some() {
        let mut export = export_command(member, VOL, before.generation.get(), None);
        export.stderr(File::create(log).unwrap());
        ublk::wait_for_export(Server(export.spawn().unwrap()))
    } else {
        attach(member, before.generation.get())
    };
    assert_eq!(
        fs::read_to_string(sys.join("queue/write_cache"))
            .unwrap()
            .trim(),
        "write through"
    );
    let counter = flushes(&sys);
    let direct = direct(&dev);
    if final_flush.is_some() {
        drop(dev);
    }
    let dev = direct;
    if redo.is_some() {
        #[repr(align(4096))]
        struct TwoPages([u8; 8192]);
        // A wide write uses the sealed redo path, not the intent window.
        let rotations = if matches!(redo, Some("expired" | "prior")) || final_flush.is_some() || fold.is_some() {
            3
        } else {
            1
        };
        for b in 0..rotations - 1 {
            let data = TwoPages([0x83 + b as u8; 8192]);
            assert_eq!(dev.write_at(&data.0, 0).unwrap(), data.0.len());
            dev.sync_all().unwrap();
        }
        let data = TwoPages([new[0]; 8192]);
        assert_eq!(dev.write_at(&data.0, 0).unwrap(), data.0.len());
        dev.sync_all().unwrap();
        let mut check = TwoPages([0; 8192]);
        dev.read_exact_at(&mut check.0, 0).unwrap();
        assert_eq!(check.0, data.0);
        let sealed = generation + rotations;
        assert_eq!(exact(sealed, 0), exact(sealed, MEMBER_BYTES - LABEL_AREA_BYTES));
        let mut cut_generation = sealed;
        if let Some(side) = final_flush.or(fold.map(|mode| {
            if mode == "append-tip" { "tip" } else { "pending-prior" }
        })) {
            let age = match side {
                "tip" | "healthy" | "pending-healthy" => 0,
                "prior" | "pending-prior" => 1,
                "expired" => 2,
                _ => panic!("unknown final flush fixture: {side}"),
            };
            let at = rel(sealed - age);
            let backup = MEMBER_BYTES - LABEL_AREA_BYTES + at;
            let raw = OpenOptions::new().read(true).write(true).open(member).unwrap();
            let mut primary = [0; 4096];
            let mut mirror = [0; 4096];
            raw.read_exact_at(&mut primary, at).unwrap();
            raw.read_exact_at(&mut mirror, backup).unwrap();
            assert_eq!(primary, mirror);
            let (arena, digest) = tidefs_canonical_frame::redo_wire::rows(&primary)
                .unwrap()
                .next()
                .expect("the checkpoint has a sealed body");
            raw.read_exact_at(&mut mirror, backup + 4096).unwrap();
            assert_eq!(blake3::hash(&mirror).as_bytes(), digest);
            let mut original = [0; 4096];
            raw.read_exact_at(&mut original, arena).unwrap();
            assert_eq!(original, mirror);
            let sequence = fs::read_to_string(sys.join("diskseq")).unwrap();
            if pending {
                let count = if fold_full { tidefs_canonical_frame::intent_wire::LIMIT } else { 1 };
                for i in 0..count {
                    let page = if i + 1 == count { pending_page } else { [i as u8; 4096] };
                    dev.write_all_at(&Page(page).0, 8192).unwrap();
                }
                let mut a = [0; 8192];
                let mut b = [0; 8192];
                for i in 0..count {
                    let slot = tidefs_canonical_frame::intent_wire::position(sealed, i);
                    raw.read_exact_at(&mut a, slot).unwrap();
                    raw.read_exact_at(&mut b, MEMBER_BYTES - LABEL_AREA_BYTES + slot).unwrap();
                    assert_eq!(&a[..8], b"TIDEVINT");
                    assert_eq!(a, b);
                }
                let mut live = Page([0; 4096]);
                dev.read_exact_at(&mut live.0, 8192).unwrap();
                assert_eq!(live.0, pending_page);
            }
            if fold_fault || (fold.is_none() && !matches!(side, "healthy" | "pending-healthy")) {
                raw.write_all_at(&[0; 4096], backup + 4096).unwrap();
                raw.sync_all().unwrap();
            }
            let damaged = fs::read(member).unwrap();
            dev.read_exact_at(&mut check.0, 0).unwrap();
            assert_eq!(check.0, data.0);
            if let Some(mode) = fold {
                let result = if fold_full || append {
                    dev.write_at(&Page(fold_page).0, fold_offset)
                } else {
                    dev.write_at(&TwoPages([fold_page[0]; 8192]).0, fold_offset)
                };
                let changed = fs::read(member).unwrap() != damaged;
                println!("\nLIVE-REDO-FOLD {mode} result={result:?} changed={changed}");
                if fold_fault {
                    assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
                    assert_eq!(
                        dev.write_at(&Page(fold_page).0, fold_offset).unwrap_err().raw_os_error(),
                        Some(libc::EIO)
                    );
                    assert!(!changed);
                    assert_eq!(fs::read(member).unwrap(), damaged);
                    assert_eq!(exact(sealed, 0), exact(sealed, MEMBER_BYTES - LABEL_AREA_BYTES));
                } else {
                    assert_eq!(result.unwrap(), if fold_full || append { 4096 } else { 8192 });
                    assert!(changed);
                    if append {
                        let at = tidefs_canonical_frame::intent_wire::position(sealed, 1);
                        let mut a = [0; 8192];
                        let mut b = [0; 8192];
                        raw.read_exact_at(&mut a, at).unwrap();
                        raw.read_exact_at(&mut b, MEMBER_BYTES - LABEL_AREA_BYTES + at).unwrap();
                        assert_eq!(&a[..8], b"TIDEVINT");
                        assert_eq!(a, b);
                        let mut live = Page([0; 4096]);
                        dev.read_exact_at(&mut live.0, fold_offset).unwrap();
                        assert_eq!(live.0, fold_page);
                    } else {
                        cut_generation += 1;
                    }
                    assert_eq!(exact(cut_generation, 0), exact(cut_generation, MEMBER_BYTES - LABEL_AREA_BYTES));
                }
                assert_eq!(fs::read_to_string(sys.join("diskseq")).unwrap(), sequence);
                println!("POWER-CUT {point} {}", exact(cut_generation, 0));
                loop {
                    thread::park();
                }
            }
            drop(dev);
            let exit = ublk::terminate_export(server);
            let report = fs::read_to_string(log).unwrap();
            let passed = report.contains("shutdown phase: backend flush complete");
            let changed = fs::read(member).unwrap() != damaged;
            println!("\nLIVE-REDO-FLUSH {side} passed={passed} exit={exit} changed={changed}");
            assert_eq!(changed, side == "pending-healthy", "{report}");
            if retained_fault {
                assert!(
                    !exit.success() && !passed && report.contains("shutdown phase: final flush failed"),
                    "{report}"
                );
            } else {
                assert!(exit.success() && passed, "{report}");
                if side == "pending-healthy" {
                    cut_generation += 1;
                    assert_eq!(exact(cut_generation, 0), exact(cut_generation, MEMBER_BYTES - LABEL_AREA_BYTES));
                }
            }
        }
        println!("POWER-CUT {point} {}", exact(cut_generation, 0));
        loop {
            thread::park();
        }
    }
    let base = exact(generation, 0);
    assert_eq!(dev.write_at(&Page(new).0, 0).unwrap(), new.len());
    if let Some(side) = intent_read {
        assert_eq!(
            dev.write_at(&Page(pending_page).0, 8192).unwrap(),
            pending_page.len()
        );
        let sequence = fs::read_to_string(sys.join("diskseq")).unwrap();
        let mut read = Page([0; 4096]);
        dev.read_exact_at(&mut read.0, 8192).unwrap();
        assert_eq!(read.0, pending_page);
        let before = fs::read(member).unwrap();
        let first = tidefs_canonical_frame::intent_wire::position(generation, 0) as usize;
        let mirror = (MEMBER_BYTES - LABEL_AREA_BYTES) as usize;
        for at in [first, first + 8192] {
            assert_eq!(&before[at..at + 8], b"TIDEVINT");
            assert_eq!(before[at..at + 8192], before[mirror + at..mirror + at + 8192]);
        }
        let mut expected = before;
        let damage = match side {
            "primary" => Some(first),
            "backup" => Some(first + mirror),
            "healthy" => None,
            _ => panic!("unknown intent read fixture: {side}"),
        };
        if let Some(at) = damage {
            // Damage only the first intent's body, not the requested slot or selector.
            let at = at + 4096;
            expected[at] ^= 0x80;
            let raw = OpenOptions::new().write(true).open(member).unwrap();
            raw.write_all_at(&expected[at..at + 1], at as u64).unwrap();
            raw.sync_all().unwrap();
        }
        dev.read_exact_at(&mut read.0, 16384).unwrap();
        assert_eq!(read.0, [0; 4096]);
        let result = dev.read_exact_at(&mut read.0, 8192);
        println!(
            "\nLIVE-INTENT-READ {side} result={result:?} pending={}",
            read.0 == pending_page
        );
        if damage.is_some() {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
            assert_eq!(read.0, [0; 4096]);
            assert_eq!(
                dev.read_exact_at(&mut read.0, 16384)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EIO)
            );
            assert_eq!(
                dev.write_at(&Page(old).0, 4096)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EIO)
            );
        } else {
            result.unwrap();
            assert_eq!(read.0, pending_page);
        }
        assert_eq!(fs::read_to_string(sys.join("diskseq")).unwrap(), sequence);
        assert_eq!(fs::read(member).unwrap(), expected);
        println!("POWER-CUT {point} {base}");
        loop {
            thread::park();
        }
    }
    if prefix {
        // Lose the primary redo copy while keeping the exact backup for
        // independent recovery after the guest is killed.
        let at = tidefs_canonical_frame::intent_wire::position(generation, 0);
        let raw = OpenOptions::new().write(true).open(member).unwrap();
        let before = fs::read(member).unwrap();
        let i = at as usize;
        let mate = (MEMBER_BYTES - LABEL_AREA_BYTES + at) as usize;
        assert_eq!(&before[i..i + 8], b"TIDEVINT");
        assert_eq!(before[i..i + 8192], before[mate..mate + 8192]);
        raw.write_all_at(&[0; 8192], at).unwrap();
        raw.sync_all().unwrap();
        let damaged = fs::read(member).unwrap();
        assert_eq!(
            dev.write_at(&Page([0xef; 4096]).0, 4096)
                .expect_err("new write acknowledged past a damaged intent mirror")
                .raw_os_error(),
            Some(libc::EIO)
        );
        assert_eq!(
            dev.write_at(&Page([0xee; 4096]).0, 8192)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EIO)
        );
        assert_eq!(fs::read(member).unwrap(), damaged);
        println!("LIVE-INTENT-PREFIX-FENCED");
        println!("POWER-CUT {point} {base}");
        loop {
            thread::park();
        }
    }
    dev.sync_all().unwrap();
    assert_eq!(flushes(&sys), counter);
    let mut page = Page([0; 4096]);
    dev.read_exact_at(&mut page.0, 0).unwrap();
    assert_eq!(page.0, new);
    // The post-ACK cut must still have only the base descriptor.
    let mut sector = [0; 4096];
    for off in [
        4096,
        8192,
        MEMBER_BYTES - LABEL_AREA_BYTES + 4096,
        MEMBER_BYTES - LABEL_AREA_BYTES + 8192,
    ] {
        raw.read_exact_at(&mut sector, off).unwrap();
        assert_eq!(sector, [0; 4096]);
    }
    raw.read_exact_at(&mut sector, rel(generation + 1)).unwrap();
    assert_ne!(
        u64::from_le_bytes(sector[56..64].try_into().unwrap()),
        generation + 1
    );
    assert_eq!(exact(generation, 0), base);
    println!("POWER-CUT {point} {base}");
    // Do not close the client or server: wait for the runner to kill the VM.
    loop {
        thread::park();
    }
}

#[test]
#[ignore = "isolated nested VM created by validation/pack-power/run.py --replayable-full-tail"]
fn replayable_takeover_after_unsealed_tail() {
    use tidefs_canonical_frame::{redo_layout, redo_wire};
    use tidefs_local_member::AttachedVolume;

    #[repr(align(4096))]
    struct Wide([u8; 8192]);

    const SIZE: u64 = 8 << 20;
    const CAPACITY: u64 = 64 << 10;
    const SNAP: [u8; 16] = [11; 16];
    let member = Path::new("/member/replayable");
    let abandoned = Wide([0xeb; 8192]);
    let follow = Wide([0xac; 8192]);
    let mut before = vec![0; CAPACITY as usize];
    before[..8192].fill(0x5a);
    let point = std::env::var("TIDEFS_TEST_PACK_POWER").unwrap();
    let repair = point.ends_with("-repair");

    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        let damaged_header = repair.then(|| {
            let raw = OpenOptions::new().read(true).write(true).open(member).unwrap();
            let end = raw.metadata().unwrap().len() - LABEL_AREA_BYTES;
            for slot in 0..redo_layout::SLOTS {
                let at = redo_layout::slot_start(slot);
                let mut header = [0; 4096];
                let mut copy = [0; 4096];
                raw.read_exact_at(&mut header, at).unwrap();
                raw.read_exact_at(&mut copy, end + at).unwrap();
                if redo_wire::decode(&header, &mut [0; 4096], ID, end, at,
                    |bytes: &[u8]| *blake3::hash(bytes).as_bytes()).unwrap()
                    .is_some_and(|(_, exact)| blake3::Hash::from_bytes(exact).to_hex().as_str() == digest)
                {
                    assert_eq!(header, copy);
                    raw.write_all_at(&[0; 4096], at).unwrap();
                    raw.sync_all().unwrap();
                    return (at, header);
                }
            }
            panic!("cut root has no mirrored header");
        });
        let reader = MemberReader::open(member, ID).unwrap();
        let view = reader.recover_pool(0).unwrap();
        let base = view.stamp();
        assert_eq!(blake3::Hash::from_bytes(base.digest).to_hex().as_str(), digest);
        assert_eq!(view.missing_root_copies(), Some(u8::from(repair)));
        assert_eq!(view.read_volume(VOL, 0, before.len()).unwrap(), before);
        assert_eq!(view.read_volume_snapshot(VOL, SNAP, 0, before.len()).unwrap(), before);
        let budget = view.inspect_append_recovery().unwrap();
        assert!(budget.abandoned_prefix_bytes > 0);
        assert_eq!(budget.abandoned_prefix_bytes, view.remaining_append_bytes());
        assert_eq!(budget.post_takeover_append_bytes, None);
        let prior = reader.recover_root(0).unwrap();
        drop(reader);
        let original = fs::read(member).unwrap();
        let export = |expected: &str| {
            let mut cmd = export_command(member, VOL, base.generation.get(), None);
            cmd.args(["--expected-root-digest", expected]);
            cmd
        };
        expect_refused(export(&"00".repeat(32)), "RootDigestMismatch");
        assert!(fs::read(member).unwrap() == original);
        if repair {
            expect_refused(
                export_command(member, VOL, base.generation.get(), None),
                "no space left on device",
            );
            assert!(fs::read(member).unwrap() == original);
        }
        if let Some((at, _)) = &damaged_header {
            // The preload verifies the exact cut witness before injecting a
            // primary write fault. The cold boot has a fresh /run.
            fs::write("/run/replayable-cut-prior", &digest).unwrap();
            let mut failed_repair = export(&digest);
            failed_repair
                .env("LD_PRELOAD", "/cut-before-seal.so")
                .env("TIDEFS_TEST_CUT_POINT", "replayable-checkpoint-error")
                .env("TIDEFS_TEST_CUT_SEAL", at.to_string());
            expect_refused(failed_repair, "INJECTED-PRIMARY-REDO-EIO");
            assert!(fs::read(member).unwrap() == original);
        }
        eprintln!("COLD-FULL-TAIL {} {digest}", budget.abandoned_prefix_bytes);
        let (srv, dev, _) = ublk::wait_for_export(Server(export(&digest).spawn().unwrap()));
        let raw = File::open(member).unwrap();
        let mut sector = [0; 4096];
        if let Some((at, header)) = damaged_header {
            raw.read_exact_at(&mut sector, at).unwrap();
            assert_eq!(sector, header);
        }
        let g = base.generation.checked_add(1).unwrap();
        let rel = redo_layout::relative(g);
        raw.read_exact_at(&mut sector, rel).unwrap();
        let end = raw.metadata().unwrap().len() - LABEL_AREA_BYTES;
        let (desc, _) = redo_wire::decode(&sector, &mut [0; 4096], ID, end, rel,
            |bytes: &[u8]| *blake3::hash(bytes).as_bytes()).unwrap().unwrap();
        assert_eq!(desc.generation, g);
        assert_ne!(desc.refs[1].offset, prior.roots.allocator.offset);
        assert!(desc.refs[1].offset < end - budget.abandoned_prefix_bytes);
        assert_eq!(desc.refs[0].digest, prior.roots.catalog.frame.digest);
        assert_eq!(desc.refs[2].digest, prior.roots.lifecycle.frame.digest);
        let at = desc.refs[1].offset;
        assert!(redo_wire::rows(&sector)
            .unwrap()
            .eq([(at, desc.refs[1].digest.as_slice())]));
        raw.read_exact_at(&mut sector, at).unwrap();
        let former = &original[at as usize..at as usize + 4096];
        assert!(former.iter().any(|&byte| byte != 0));
        assert_ne!(former, sector);

        let mut actual = vec![0; before.len()];
        dev.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, before);
        let io = direct(&dev);
        assert_eq!(io.write_at(&follow.0, 8192).unwrap(), follow.0.len());
        io.sync_all().unwrap();
        let mut live = before.clone();
        live[8192..16384].copy_from_slice(&follow.0);
        dev.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, live);
        drop(io);
        drop(dev);
        stop_export(srv);
        let reader = MemberReader::open(member, ID).unwrap();
        let view = reader.recover_pool(g.get()).unwrap();
        assert_eq!(view.remaining_append_bytes(), 0);
        assert_eq!(view.read_volume(VOL, 0, live.len()).unwrap(), live);
        assert_eq!(view.read_volume_snapshot(VOL, SNAP, 0, before.len()).unwrap(), before);
        println!("COLD-CHECKED {point} generation={} digest={digest} allocator={}",
            view.stamp().generation, desc.refs[1].offset);
        return;
    }

    let seed = |path: &Path, size| {
        let mut pool = LocalPool::create_replayable(path, ID, size).unwrap();
        pool.create_volume(VOL, CAPACITY).unwrap();
        // Establish several dead prefix allocations before pinning the live image.
        for byte in [0x11, 0x22, 0x33, 0x44, 0x5a] {
            pool.write_volume(VOL, 0, &[byte; 8192]).unwrap();
        }
        let view = pool.view().unwrap();
        let base = view.stamp();
        drop(pool);
        LocalPool::snapshot_volume_offline(path, ID, base.generation.get(), VOL, SNAP).unwrap()
    };
    let probe = Path::new("/member/full-tail-sizing");
    let base = seed(probe, SIZE);
    let mut owner = AttachedVolume::open(probe, ID, VOL, base.generation.get()).unwrap();
    owner.complete_block_write(0, &abandoned.0).unwrap();
    drop(owner);
    let reader = MemberReader::open(probe, ID).unwrap();
    let room = reader.recover_pool(0).unwrap().remaining_append_bytes();
    drop(reader);
    fs::remove_file(probe).unwrap();

    let size = SIZE - room;
    let base = seed(member, size);
    let after_attach = base.generation.checked_add(1).unwrap();
    let cut = redo_layout::relative(after_attach.checked_add(1).unwrap()) + size - LABEL_AREA_BYTES;
    let mut cmd = export_command(member, VOL, base.generation.get(), None);
    let (_srv, dev, _) = ublk::wait_for_export(Server(cmd
        .env("LD_PRELOAD", "/cut-before-seal.so")
        .env("TIDEFS_TEST_CUT_POINT", &point)
        .env("TIDEFS_TEST_CUT_SEAL", cut.to_string())
        .spawn().unwrap()));
    let raw = File::open(member).unwrap();
    let rel = redo_layout::relative(after_attach);
    let mut sector = [0; 4096];
    raw.read_exact_at(&mut sector, rel).unwrap();
    let (desc, digest) = redo_wire::decode(&sector, &mut [0; 4096], ID, size - LABEL_AREA_BYTES, rel,
        |bytes: &[u8]| *blake3::hash(bytes).as_bytes()).unwrap().unwrap();
    assert_eq!(desc.generation, after_attach);
    assert_eq!(desc.parent, base.digest);
    fs::write("/run/replayable-cut-prior", blake3::Hash::from_bytes(digest).to_hex().as_str()).unwrap();
    let result = direct(&dev).write_at(&abandoned.0, 0);
    panic!("the wide write returned instead of waiting for the cut: {result:?}");
}

#[test]
#[ignore = "isolated nested VM created by validation/pack-power/run.py --native-budget"]
fn native_indexed_checkpoint_budget() {
    const BLOCK: u64 = 4096;
    const CAPACITY: u64 = 256 * BLOCK;
    const INITIAL: usize = 60 * BLOCK as usize;
    const SHARED: u64 = BLOCK;
    const SPLIT: u64 = 31 * BLOCK;
    let member = Path::new("/member/native-indexed");
    let expected = |offset: u64| match offset {
        SHARED => 0x7b,
        at if at < INITIAL as u64 => 0x31,
        _ => 0,
    };
    let digest_hex = |stamp: tidefs_local_member::RootStamp| {
        blake3::Hash::from_bytes(stamp.digest).to_hex().to_string()
    };
    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        let reader = MemberReader::open(member, ID).unwrap();
        let view = reader.recover_pool(0).unwrap();
        assert_eq!(digest_hex(view.stamp()), digest);
        assert_eq!(view.remaining_append_bytes(), 0);
        let generation = view.stamp().generation.get();
        for offset in (0..CAPACITY).step_by(BLOCK as usize) {
            assert_eq!(
                view.read_volume(VOL, offset, BLOCK as usize).unwrap(),
                [expected(offset); 4096]
            );
        }
        drop(reader);
        let device = File::open(member).unwrap();
        native_load(&device, &digest, false).unwrap();
        let disk = File::open("/dev/tidefs").unwrap();
        let mut page = Page([0; 4096]);
        for offset in (0..CAPACITY).step_by(BLOCK as usize) {
            disk.read_exact_at(&mut page.0, offset).unwrap();
            assert_eq!(page.0, [expected(offset); 4096]);
        }
        println!("\nCOLD-CHECKED native-budget generation={generation} digest={digest}");
        return;
    }

    let seed = |path, size| {
        let mut pool = LocalPool::create_new(path, ID, size).unwrap();
        pool.create_volume(VOL, CAPACITY).unwrap();
        let part = [0x31; 16 * BLOCK as usize];
        let mut stamp = pool.view().unwrap().stamp();
        for at in (0..INITIAL).step_by(part.len()) {
            stamp = pool
                .write_volume(VOL, at as u64, &part[..(INITIAL - at).min(part.len())])
                .unwrap();
        }
        (stamp, pool.view().unwrap().remaining_append_bytes())
    };
    // Derive the target member size from an independently seeded member so
    // exactly six append frames remain, without patching any media bytes.
    let large = 8 * 1024 * 1024;
    let probe = Path::new("/member/probe");
    let (_, room) = seed(probe, large);
    fs::remove_file(probe).unwrap();
    let (base, room) = seed(member, large - room + 6 * BLOCK);
    assert_eq!(room, 6 * BLOCK);

    let lower = File::open(member).unwrap();
    native_load(&lower, &digest_hex(base), true).unwrap();
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tidefs")
        .unwrap();
    let io = direct(&handle);
    let fingerprint = || blake3::hash(&fs::read(member).unwrap());
    let before = fingerprint();
    // Shape-preserving updates to chunks 31 and 32 span two leaves: two
    // data, two leaves, a root and two pool leaves cannot fit in six slots.
    assert_eq!(
        io.write_at(&Page([0xef; 4096]).0, SPLIT)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENOSPC)
    );
    assert_eq!(fingerprint(), before);
    println!("\nNATIVE-BUDGET-REFUSED-UNCHANGED");
    // This updates chunks 1 and 2, which share one leaf. It consumes all
    // six slots and proves the refusal did not fence the current writer.
    assert_eq!(
        io.write_at(&Page([0x7b; 4096]).0, SHARED).unwrap(),
        BLOCK as usize
    );
    io.sync_all().unwrap();
    assert_ne!(fingerprint(), before);
    let mut page = Page([0; 4096]);
    io.read_exact_at(&mut page.0, SHARED).unwrap();
    assert_eq!(page.0, [0x7b; 4096]);
    let expected = base.generation.get() + 2; // takeover then overwrite
    let mut desc = [0; 4096];
    lower
        .read_exact_at(
            &mut desc,
            tidefs_canonical_frame::root_wire::slot_offset(expected),
        )
        .unwrap();
    assert_eq!(
        u64::from_le_bytes(desc[56..64].try_into().unwrap()),
        expected
    );
    let selected = blake3::Hash::from_bytes(desc[4064..].try_into().unwrap()).to_hex();
    println!("POWER-CUT native-budget {selected}");
    loop {
        thread::park();
    }
}

#[test]
#[ignore = "isolated nested VM created by validation/pack-power/run.py --native-replay-write"]
fn native_replayable_write_handoff() {
    use tidefs_canonical_frame::{intent_wire, redo_layout};
    const BLOCK: u64 = 4096;
    const MEMBER_BYTES: u64 = 8 * 1024 * 1024;
    const CAPACITY: u64 = 128 * BLOCK;
    const SEEDED: u64 = 60 * BLOCK;
    let point = std::env::var("TIDEFS_TEST_PACK_POWER").unwrap();
    let rotate = point == "native-replay-rotate";
    let prefix = point == "native-replay-prefix";
    let intent_read = point.strip_prefix("native-replay-read-");
    let intent_flush = point.strip_prefix("native-replay-flush-");
    let check_prefix = intent_read.or(intent_flush);
    assert!(rotate || prefix || check_prefix.is_some() || point == "native-replay-intent");
    let sealed_writes = if rotate { intent_wire::LIMIT } else { 0 };
    let ops = sealed_writes + 1 + usize::from(check_prefix.is_some());
    let member = Path::new("/member/native-replayable");
    let write = |n: usize| {
        let at = if n % 2 == 0 { 31 * BLOCK } else { BLOCK };
        (at, 0x80 + n as u8)
    };
    let expect = |offset, n| {
        (0..n)
            .rev()
            .find_map(|i| {
                let (at, byte) = write(i);
                (at == offset).then_some(byte)
            })
            .unwrap_or(if offset < SEEDED { 0x31 } else { 0 })
    };
    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        let before = blake3::hash(&fs::read(member).unwrap());
        let lower = File::open(member).unwrap();
        assert_native_refusal(&lower, &digest, true, libc::EUCLEAN);
        assert_native_refusal(&lower, &digest, false, libc::EUCLEAN);
        drop(lower);
        assert_eq!(blake3::hash(&fs::read(member).unwrap()), before);
        let reader = MemberReader::open(member, ID).unwrap();
        assert!(matches!(
            reader.recover_pool(0),
            Err(Error::VolumeIntentNeedsReplay)
        ));
        drop(reader);
        let mut export = export_command(member, VOL, 0, None);
        export.args(["--expected-root-digest", &digest]);
        let (server, disk, _) = ublk::wait_for_export(Server(export.spawn().unwrap()));
        let io = direct(&disk);
        let mut out = Page([0; 4096]);
        for at in (0..CAPACITY).step_by(BLOCK as usize) {
            io.read_exact_at(&mut out.0, at).unwrap();
            assert_eq!(out.0, [expect(at, ops); 4096], "offset {at}");
        }
        assert_eq!(
            io.write_at(&Page([0xef; 4096]).0, SEEDED + BLOCK).unwrap(),
            4096
        );
        io.sync_all().unwrap();
        drop(io);
        drop(disk);
        stop_export(server);
        let reader = MemberReader::open(member, ID).unwrap();
        let view = reader.recover_pool(0).unwrap();
        assert_eq!(
            view.read_volume(VOL, SEEDED + BLOCK, 4096).unwrap(),
            [0xef; 4096]
        );
        let generation = view.stamp().generation.get();
        let recovered = blake3::Hash::from_bytes(view.stamp().digest)
            .to_hex()
            .to_string();
        drop(reader);
        let lower = File::open(member).unwrap();
        native_load(&lower, &recovered, false).unwrap();
        let io = File::open("/dev/tidefs").unwrap();
        for at in (0..CAPACITY).step_by(BLOCK as usize) {
            io.read_exact_at(&mut out.0, at).unwrap();
            let expected = if at == SEEDED + BLOCK {
                0xef
            } else {
                expect(at, ops)
            };
            assert_eq!(out.0, [expected; 4096], "offset {at}");
        }
        println!("\nCOLD-CHECKED {point} generation={generation} digest={digest}");
        return;
    }
    let mut create = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    let created = create
        .args([
            "pool",
            "create",
            &"07".repeat(16),
            "--devices",
            member.to_str().unwrap(),
            "--canonical-member",
            &"08".repeat(16),
            "--member-bytes",
            &MEMBER_BYTES.to_string(),
            "--file-devices",
            "--replayable",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let mut pool = LocalPool::import(member, ID, 0).unwrap();
    pool.create_volume(VOL, CAPACITY).unwrap();
    let part = [0x31; 16 * BLOCK as usize];
    let mut before = pool.view().unwrap().stamp();
    for at in (0..SEEDED).step_by(part.len()) {
        before = pool
            .write_volume(VOL, at, &part[..((SEEDED - at) as usize).min(part.len())])
            .unwrap();
    }
    drop(pool);
    let lower = File::open(member).unwrap();
    native_load(
        &lower,
        &blake3::Hash::from_bytes(before.digest).to_hex(),
        true,
    )
    .unwrap();
    let dev = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tidefs")
        .unwrap();
    let io = direct(&dev);
    let mut page = Page([0; 4096]);
    let base = before.generation.checked_add(1).unwrap();
    let expected_g = base.checked_add(u64::from(rotate)).unwrap();
    let mut header = [0; 4096];
    let mut body = [0; 4096];
    let exact = |generation, header: &mut [u8; 4096], body: &mut [u8; 4096]| {
        // Both actual mirror headers must attest the very same root. Never
        // derive the cut token from a userspace repack or a later takeover.
        let at = redo_layout::relative(generation);
        lower.read_exact_at(header, at).unwrap();
        lower
            .read_exact_at(
                body,
                MEMBER_BYTES - tidefs_canonical_frame::member_label::LABEL_AREA_BYTES + at,
            )
            .unwrap();
        assert_eq!(header, body);
        let (desc, exact) = tidefs_canonical_frame::redo_wire::decode(
            header,
            body,
            ID,
            MEMBER_BYTES - tidefs_canonical_frame::member_label::LABEL_AREA_BYTES,
            at,
            &|bytes: &[u8]| *blake3::hash(bytes).as_bytes(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(desc.generation, generation);
        exact
    };
    let initial = exact(base, &mut header, &mut body);
    for n in 0..ops {
        let (at, val) = write(n);
        assert_eq!(io.write_at(&Page([val; 4096]).0, at).unwrap(), 4096);
        io.sync_all().unwrap();
        io.read_exact_at(&mut page.0, at).unwrap();
        assert_eq!(page.0, [val; 4096]);
        if n + 1 == intent_wire::LIMIT {
            assert_eq!(exact(base, &mut header, &mut body), initial);
        }
    }
    if let Some(side) = check_prefix {
        use std::os::unix::fs::MetadataExt;

        let rdev = io.metadata().unwrap().rdev();
        let seq = format!(
            "/sys/dev/block/{}:{}/diskseq",
            libc::major(rdev),
            libc::minor(rdev)
        );
        let diskseq = fs::read_to_string(&seq).unwrap();
        let mut expected = fs::read(member).unwrap();
        let backup = (MEMBER_BYTES - LABEL_AREA_BYTES) as usize;
        let slot_bytes = std::mem::size_of::<intent_wire::Image>();
        for n in 0..ops {
            let at = intent_wire::position(expected_g.get(), n) as usize;
            assert_eq!(&expected[at..at + 8], b"TIDEVINT");
            assert_eq!(
                expected[at..at + slot_bytes],
                expected[backup + at..backup + at + slot_bytes]
            );
        }
        let first = intent_wire::position(expected_g.get(), 0) as usize;
        let damage = match side {
            "primary" => Some(first),
            "backup" => Some(first + backup),
            "healthy" => None,
            _ => panic!("unknown native intent copy: {side}"),
        };
        if let Some(at) = damage {
            // Leave both selectors and the requested later intent intact.
            let at = at + BLOCK as usize;
            expected[at] ^= 0x80;
            let raw = OpenOptions::new().write(true).open(member).unwrap();
            raw.write_all_at(&expected[at..at + 1], at as u64).unwrap();
            raw.sync_all().unwrap();
        }
        io.read_exact_at(&mut page.0, SEEDED).unwrap();
        assert_eq!(page.0, [0; 4096]);
        if intent_flush.is_some() {
            let result = io.sync_all();
            println!("\nLIVE-NATIVE-INTENT-FLUSH {side} result={result:?}");
            if damage.is_some() {
                assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
                assert_eq!(io.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
                assert_eq!(
                    io.read_exact_at(&mut page.0, SEEDED)
                        .unwrap_err()
                        .raw_os_error(),
                    Some(libc::EIO),
                    "flush must fence even reads not using the damaged prefix"
                );
            } else {
                result.unwrap();
            }
        }
        let (at, byte) = write(1);
        let result = io.read_exact_at(&mut page.0, at);
        if intent_read.is_some() {
            println!(
                "\nLIVE-NATIVE-INTENT-READ {side} result={result:?} pending={}",
                page.0 == [byte; 4096]
            );
        }
        if damage.is_some() {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
            assert_eq!(page.0, [0; 4096]);
            assert_eq!(
                io.read_exact_at(&mut page.0, SEEDED)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EIO)
            );
            assert_eq!(
                io.write_at(&Page([0xef; 4096]).0, SEEDED)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EIO)
            );
        } else {
            result.unwrap();
            assert_eq!(page.0, [byte; 4096]);
        }
        assert_eq!(fs::read_to_string(&seq).unwrap(), diskseq);
        assert_eq!(fs::read(member).unwrap(), expected);
    }
    if prefix {
        let at = intent_wire::position(expected_g.get(), 0);
        let member_io = OpenOptions::new().write(true).open(member).unwrap();
        let before = fs::read(member).unwrap();
        let i = at as usize;
        let mate = (MEMBER_BYTES - LABEL_AREA_BYTES + at) as usize;
        assert_eq!(&before[i..i + 8], b"TIDEVINT");
        assert_eq!(before[i..i + 8192], before[mate..mate + 8192]);
        member_io.write_all_at(&[0; 8192], at).unwrap();
        member_io.sync_all().unwrap();
        let damaged = fs::read(member).unwrap();
        for (off, fill) in [(BLOCK, 0xee), (2 * BLOCK, 0xed)] {
            assert_eq!(
                io.write_at(&Page([fill; 4096]).0, off)
                    .expect_err("native writer acknowledged past a damaged intent mirror")
                    .raw_os_error(),
                Some(libc::EIO)
            );
        }
        assert_eq!(fs::read(member).unwrap(), damaged);
        println!("\nLIVE-NATIVE-INTENT-PREFIX-FENCED");
    }
    let selected = exact(expected_g, &mut header, &mut body);
    assert_eq!(selected != initial, rotate);
    let after = expected_g.checked_add(1).unwrap();
    lower
        .read_exact_at(&mut header, redo_layout::relative(after))
        .unwrap();
    assert_ne!(
        u64::from_le_bytes(header[56..64].try_into().unwrap()),
        after.get()
    );
    println!(
        "\nPOWER-CUT {point} {}",
        blake3::Hash::from_bytes(selected).to_hex()
    );
    loop {
        thread::park();
    }
}

#[test]
#[ignore = "requires the isolated pack-power guest and its private /run"]
fn replayable_image_ram_uses_host_cell() {
    use tidefs_cache_core::{PeerReadReservation, initialize_mounted_ram_slots, set_mounted_ram_slots};
    use tidefs_cache_core::governor::Governor;

    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(), Ok("1"));
    let member = Path::new("/member/image-ram");
    let mut pool = LocalPool::create_replayable(member, ID, 8 << 20).unwrap();
    pool.create_volume(VOL, 65536).unwrap();
    let seed = pool.write_volume(VOL, 0, &[0x59; 4096]).unwrap();
    drop(pool);
    initialize_mounted_ram_slots(1).unwrap();

    let check = |disk: &File, offset, expected| {
        let mut got = Page([0; 4096]);
        disk.read_exact_at(&mut got.0, offset).unwrap();
        assert_eq!(got.0, [expected; 4096]);
    };
    let write = |disk: &File, offset, value| {
        assert_eq!(disk.write_at(&Page([value; 4096]).0, offset).unwrap(), 4096);
        disk.sync_all().unwrap();
        check(disk, offset, value);
        check(disk, 0, 0x59);
    };

    let whole = Governor::mounted_read_cache_on_host();
    assert_eq!(whole.mounted_read_cache_host_status(), "reserved");
    let (server, dev, _) = attach(member, seed.generation.get());
    let disk = direct(&dev);
    drop(dev);
    write(&disk, 4096, 0xa2);
    drop(whole);
    // The full policy denied the optional cache, not the live writer.
    assert_eq!(set_mounted_ram_slots(1).unwrap(), 1);
    drop(disk);
    stop_export(server);
    println!("IMAGE-RAM full node: exact writes and no retained cell");

    let (server, dev, sys) = attach(member, seed.generation.get());
    let disk = direct(&dev);
    drop(dev);
    let seq = fs::read_to_string(sys.join("diskseq")).unwrap();
    write(&disk, 8192, 0xb3);
    check(&disk, 4096, 0xa2);
    assert_eq!(fs::read_to_string(sys.join("diskseq")).unwrap(), seq);
    assert!(!PeerReadReservation::on_host(ID.pool, VOL.0).permits_retention(),
        "live replayable writer did not reserve the dataset verification cell");
    assert_eq!(set_mounted_ram_slots(1).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(Governor::mounted_read_cache_on_host().mounted_read_cache_host_status(), "bypassed");
    drop(disk);
    stop_export(server);
    assert_eq!(set_mounted_ram_slots(1).unwrap(), 1);
    println!("IMAGE-RAM live owner held one shared cell and released it on return");

    let reader = MemberReader::open(member, ID).unwrap();
    let cold = reader.recover_pool(seed.generation.get()).unwrap();
    for (offset, value) in [(0, 0x59), (4096, 0xa2), (8192, 0xb3), (12288, 0)] {
        assert_eq!(cold.read_volume(VOL, offset, 4096).unwrap(), [value; 4096]);
    }
    println!("IMAGE-RAM cold data and hole exact");
}

#[test]
#[ignore = "requires the isolated pack-power guest and its private /run"]
fn replayable_image_ram_isolates_datasets() {
    use tidefs_cache_core::{PeerReadReservation, initialize_mounted_ram_slots, set_mounted_ram_slots};

    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(), Ok("1"));
    const B: DatasetId = DatasetId([5; 16]);
    const C: DatasetId = DatasetId([6; 16]);
    let member = Path::new("/member/dataset-images");
    let mut pool = LocalPool::create_replayable(member, ID, 8 << 20).unwrap();
    pool.create_volume(VOL, 65536).unwrap();
    pool.create_volume(B, 65536).unwrap();
    // More than one configured image bucket can hold. Both volumes still
    // participate in verifying the same two retained Pool roots.
    pool.write_volume(VOL, 0, &[0x59; 48 * 1024]).unwrap();
    let seed = pool.write_volume(B, 0, &[0x73; 4096]).unwrap();
    drop(pool);
    initialize_mounted_ram_slots(1).unwrap();
    let claim = |dataset: DatasetId| PeerReadReservation::on_host(ID.pool, dataset.0);
    let competing_a = claim(VOL);
    assert_eq!(competing_a.status(), "reserved");

    let (server, dev, sys) = ublk::wait_for_export(Server(
        export_command(member, B, seed.generation.get(), None).spawn().unwrap(),
    ));
    let disk = direct(&dev);
    drop(dev);
    let diskseq = fs::read_to_string(sys.join("diskseq")).unwrap();
    for (offset, value) in [(4096, 0xb3), (8192, 0x85)] {
        assert_eq!(disk.write_at(&Page([value; 4096]).0, offset).unwrap(), 4096);
        disk.sync_all().unwrap();
        let mut bytes = Page([0; 4096]);
        disk.read_exact_at(&mut bytes.0, offset).unwrap();
        assert_eq!(bytes.0, [value; 4096]);
    }
    assert_eq!(fs::read_to_string(sys.join("diskseq")).unwrap(), diskseq);
    assert_eq!(claim(B).status(), "bypassed", "writer did not claim dataset B separately");
    assert_eq!(claim(C).status(), "reserved", "unrelated dataset had no room in the shared slot");
    drop(competing_a);
    assert_eq!(claim(VOL).status(), "reserved", "writer spent the contended A allowance");
    assert_eq!(set_mounted_ram_slots(1).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    println!("IMAGE-DATASETS A occupied, B retained, C independently admitted");

    drop(disk);
    stop_export(server);
    assert_eq!(set_mounted_ram_slots(1).unwrap(), 1);
    assert_eq!(claim(B).status(), "reserved");
    let reader = MemberReader::open(member, ID).unwrap();
    let cold = reader.recover_pool(seed.generation.get()).unwrap();
    assert_eq!(cold.read_volume(VOL, 0, 48 * 1024).unwrap(), [0x59; 48 * 1024]);
    for (offset, value) in [(0, 0x73), (4096, 0xb3), (8192, 0x85), (12288, 0)] {
        assert_eq!(cold.read_volume(B, offset, 4096).unwrap(), [value; 4096]);
    }
    println!("IMAGE-DATASETS B returned its credit; cold A and B exact");
}
