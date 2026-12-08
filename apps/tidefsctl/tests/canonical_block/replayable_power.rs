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
    assert!(matches!(
        point.as_str(),
        "replayable"
            | "replayable-native"
            | "replayable-before"
            | "replayable-partial"
            | "replayable-store-error"
            | "replayable-checkpoint"
            | "replayable-wide-checkpoint"
            | "replayable-checkpoint-error"
    ));
    let store_error = point == "replayable-store-error";
    let native = point == "replayable-native";
    let wide = point == "replayable-wide-checkpoint";
    let seal_error = point == "replayable-checkpoint-error";
    let checkpoint = wide || seal_error || point == "replayable-checkpoint";
    let preack = matches!(point.as_str(), "replayable-before" | "replayable-partial");
    let member = Path::new("/member/replayable");
    let snapshot = [11; 16];
    let old = [0x5a; 4096];
    let new = [0xa7; 4096];
    let want = if preack {
        old
    } else if seal_error {
        [0xef; 4096]
    } else {
        new
    };
    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        if native {
            let before = blake3::hash(&fs::read(member).unwrap());
            assert_native_refusal(&File::open(member).unwrap(), &digest, false, libc::EUCLEAN);
            assert_eq!(blake3::hash(&fs::read(member).unwrap()), before);
            println!("\nNATIVE-REFUSED-PENDING {digest}");
        }
        let reader = MemberReader::open(member, ID).unwrap();
        let expected = if preack || seal_error {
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
        drop(reader);
        let mut export = export_command(member, VOL, expected, None);
        export.args(["--expected-root-digest", &digest]);
        let (server, dev, _) = ublk::wait_for_export(Server(export.spawn().unwrap()));
        let io = direct(&dev);
        let mut output = Page([0; 4096]);
        io.read_exact_at(&mut output.0, 0).unwrap();
        assert_eq!(output.0, want);
        if seal_error {
            io.read_exact_at(&mut output.0, 4096).unwrap();
            assert_eq!(output.0, want);
            io.read_exact_at(&mut output.0, 8192).unwrap();
            assert_eq!(output.0, [0; 4096]);
        }
        if wide || store_error {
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
            let rw = OpenOptions::new()
                .read(true)
                .write(true)
                .open(member)
                .unwrap();
            assert_native_refusal(&rw, &tip, true, libc::EOPNOTSUPP);
            drop(rw);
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
    const MEMBER_BYTES: u64 = 8388608;
    let generation = before.generation.get() + 1; // write must not advance the exact base
    let rel = |g| (3 + 51 * (g % 3)) * 4096;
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
                    let copy = if store_error || seal_error {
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
    let (_server, dev, sys) = attach(member, before.generation.get());
    assert_eq!(
        fs::read_to_string(sys.join("queue/write_cache"))
            .unwrap()
            .trim(),
        "write through"
    );
    let counter = flushes(&sys);
    let dev = direct(&dev);
    let base = exact(generation, 0);
    assert_eq!(dev.write_at(&Page(new).0, 0).unwrap(), new.len());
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
