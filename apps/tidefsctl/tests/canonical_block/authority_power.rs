// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Run only inside the private two-disk guest from validation/pack-power.
use super::*;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
const FINAL: &str = "tidefs-authority-1.tpack";
const STAGE: &str = ".tidefs-authority-stage";
fn console(s: &str) {
    writeln!(
        OpenOptions::new().write(true).open("/dev/console").unwrap(),
        "{s}"
    )
    .unwrap();
}
pub(super) fn root(f: &Fixture, g: u64) -> String {
    let mut digest = [0; 32];
    File::open(&f.member)
        .unwrap()
        .read_exact_at(&mut digest, (g % 2 + 1) * 4096 + 4064)
        .unwrap();
    blake3::Hash::from_bytes(digest).to_hex().to_string()
}
const REUSE_OFFSET: u64 = 16384;
const IMAGE_BYTES: usize = 20480;
const SNAPSHOT: [u8; 16] = [0xab; 16];

#[test]
#[ignore = "requires the isolated two-disk pack-power guest"]
fn pack_job_status_survives_writer_fence() {
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let f = Fixture {
        sock: tmp.path().join("job.sock"),
        _dir: tmp,
        member: "/member/data".into(),
        tier: "/tier/packs".into(),
        size: 2 * LABEL_AREA_BYTES + 48 * 4096,
    };
    const BASE: u64 = 8;
    const POINT: &str = "bank-job-fenced";
    let pack = f.tier.join("tidefs-bank-0.tpack");
    let mut image = vec![0; IMAGE_BYTES];
    image[..4096].fill(0x74);
    image[8192..12288].fill(0x51);
    let mut snapshot = vec![0; IMAGE_BYTES];
    snapshot[..4096].fill(0x35);
    let rel = tidefs_canonical_frame::root_wire::slot_offset(BASE + 1);
    let backup = f.size - LABEL_AREA_BYTES + rel;
    let pending = |bytes: &[u8]| {
        let Decoded::Present { descriptor, digest } = decode(bytes, backup as usize, BASE + 1) else {
            panic!("the first descriptor write did not persist");
        };
        assert_eq!(descriptor.generation.get(), BASE + 1);
        let Decoded::Present { descriptor: old, .. } = decode(bytes, rel as usize, BASE + 1) else {
            panic!("the failed primary should still contain the predecessor");
        };
        assert_eq!(old.generation.get(), BASE - 1);
        blake3::Hash::from_bytes(digest).to_hex().to_string()
    };
    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        assert_eq!(pending(&fs::read(&f.member).unwrap()), digest);
        let sealed = fs::read(&pack).unwrap();
        let (srv, device, direct) = f.attach(BASE + 1, &digest);
        assert_eq!(f.job("status", None)["generation"], BASE + 2);
        let mut actual = vec![0; IMAGE_BYTES];
        device.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, image);
        direct.write_all_at(&Page([0x86; 4096]).0, REUSE_OFFSET).unwrap();
        direct.sync_all().unwrap();
        image[REUSE_OFFSET as usize..].fill(0x86);
        drop(direct);
        drop(device);
        stop_export(srv);
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let view = reader.recover_pool(BASE + 3).unwrap();
        assert_eq!(view.read_volume(VOL, 0, IMAGE_BYTES).unwrap(), image);
        assert_eq!(view.read_volume_snapshot(VOL, SNAPSHOT, 0, IMAGE_BYTES).unwrap(), snapshot);
        assert_eq!(fs::read(pack).unwrap(), sealed);
        console(&format!("COLD-CHECKED {POINT} generation={}", BASE + 3));
        return;
    }

    fs::create_dir(&f.tier).unwrap();
    fs::set_permissions(&f.tier, fs::Permissions::from_mode(0o700)).unwrap();
    let vol = f.provision_with_slots(Some(2));
    let (_srv, device, direct) = f.attach_with(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
        |cmd| {
            cmd.env("LD_PRELOAD", "/cut-before-seal.so")
                .env("TIDEFS_TEST_CUT_POINT", POINT)
                .env("TIDEFS_TEST_CUT_SEAL", rel.to_string());
        },
    );
    direct.write_all_at(&Page([0x35; 4096]).0, 0).unwrap();
    let st = f.job("status", None);
    let instance = st["instance"].as_str().unwrap();
    f.snap(&"ab".repeat(16), instance, st["generation"].as_u64().unwrap());
    direct.write_all_at(&Page([0x74; 4096]).0, 0).unwrap();
    direct.write_all_at(&Page([0x51; 4096]).0, 8192).unwrap();
    direct.sync_all().unwrap();
    assert_eq!(f.job("status", None)["generation"], BASE);
    for path in [Path::new("/member"), Path::new("/tier")] {
        File::open(path).unwrap().sync_all().unwrap();
    }
    fs::write("/run/bank-cut-prior", []).unwrap();
    f.job("compact-one", Some(instance));
    let fenced = f.wait("fenced");
    assert_eq!(fenced["instance"], instance);
    assert_eq!(fenced["generation"], BASE);
    assert_eq!(fenced["available_frames"], 0);
    let bytes = fs::read(&f.member).unwrap();
    let sealed = fs::read(&pack).unwrap();
    assert!(tidefs_linux_fsverity::enforced(&File::open(&pack).unwrap()).unwrap());
    for action in ["pause", "resume", "cancel", "compact-one", "recycle-one"] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["block", "reclaim", action, "--instance", instance, "--socket"]).arg(&f.sock);
        crate::ublk::expect_refused(cmd, "reclaim command refused by owner");
    }
    let mut capture = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    capture.args(["block", "snapshot", &"ac".repeat(16), "--instance", instance,
        "--expected-generation", &BASE.to_string(), "--socket"]).arg(&f.sock);
    crate::ublk::expect_refused(capture, "snapshot refused or publication uncertain");
    assert_eq!(direct.write_at(&Page([0x86; 4096]).0, REUSE_OFFSET).unwrap_err().raw_os_error(), Some(libc::EIO));
    assert_eq!(device.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
    assert_eq!(fs::read(&f.member).unwrap(), bytes);
    assert_eq!(fs::read(&pack).unwrap(), sealed);
    console(&format!("POWER-CUT {POINT} {}", pending(&bytes)));
    loop {
        thread::park();
    }
}

#[test]
#[ignore = "requires the isolated two-disk pack-power guest"]
fn pack_bank_takeover_after_unsealed_tail() {
    const BASE: u64 = 9;
    const FOLLOW: u64 = 16384;
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let sock = tmp.path().join("job.sock");
    let f = Fixture {
        _dir: tmp,
        member: "/member/data".into(),
        tier: "/tier/packs".into(),
        sock,
        // Six genesis/create frames, five per write, three for the move,
        // and two for capture. The unacknowledged write spends the last five.
        size: 2 * LABEL_AREA_BYTES + 31 * 4096,
    };
    let point = std::env::var("TIDEFS_TEST_PACK_POWER").unwrap();
    let missing = match point.as_str() {
        "bank-full-tail" => None,
        "bank-full-tail-tip" => Some(tidefs_canonical_frame::root_wire::slot_offset(BASE)),
        "bank-full-tail-prior" => Some(
            f.size - LABEL_AREA_BYTES + tidefs_canonical_frame::root_wire::slot_offset(BASE - 1),
        ),
        _ => panic!("unknown cut {point}"),
    };
    let pack = f.tier.join("tidefs-bank-0.tpack");
    let mut image = vec![0; IMAGE_BYTES];
    image[..4096].fill(0x74);
    image[8192..12288].fill(0x51);
    let mut snapshot = vec![0; IMAGE_BYTES];
    snapshot[..4096].fill(0x35);

    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        assert_eq!(root(&f, BASE), digest);
        let damaged = missing.map(|offset| {
            let raw = OpenOptions::new().read(true).write(true).open(&f.member).unwrap();
            let mut original = [0; 4096];
            raw.read_exact_at(&mut original, offset).unwrap();
            assert_ne!(original, [0; 4096]);
            raw.write_all_at(&[0; 4096], offset).unwrap();
            raw.sync_all().unwrap();
            (offset as usize, original)
        });
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let view = reader.recover_pool(BASE).unwrap();
        assert_eq!(view.stamp().generation.get(), BASE);
        assert_eq!(view.missing_root_copies(), Some(u8::from(missing.is_some())));
        assert_eq!(view.read_volume(VOL, 0, IMAGE_BYTES).unwrap(), image);
        assert_eq!(view.read_volume_snapshot(VOL, SNAPSHOT, 0, IMAGE_BYTES).unwrap(), snapshot);
        let budget = view.inspect_append_recovery().unwrap();
        assert_eq!(view.remaining_append_bytes(), 5 * 4096);
        assert_eq!(budget.abandoned_prefix_bytes, view.remaining_append_bytes());
        assert_eq!(budget.post_takeover_append_bytes, None);
        let prior = reader.recover_root(BASE).unwrap();
        drop(reader);
        let original = fs::read(&f.member).unwrap();
        let sealed = fs::read(&pack).unwrap();
        crate::ublk::expect_refused(f.command(BASE, &"00".repeat(32)), "RootDigestMismatch");
        assert_eq!(fs::read(&f.member).unwrap(), original);
        if let Some((offset, _)) = &damaged {
            let mut failed = f.command(BASE, &digest);
            failed.env("LD_PRELOAD", "/cut-before-seal.so")
                .env("TIDEFS_TEST_CUT_POINT", "bank-repair-eio")
                .env("TIDEFS_TEST_CUT_SEAL", offset.to_string());
            crate::ublk::expect_refused(failed, "INJECTED-PACK-REPAIR-EIO");
            assert_eq!(fs::read(&f.member).unwrap(), original);
            assert_eq!(fs::read(&pack).unwrap(), sealed);
        }

        let (srv, device, direct) = f.attach(BASE, &digest);
        let reader_bytes = fs::read(&f.member).unwrap();
        let at = tidefs_canonical_frame::root_wire::slot_offset(BASE + 1) as usize;
        let Decoded::Present { descriptor, .. } = decode(&reader_bytes, at, BASE + 1) else {
            panic!("takeover did not publish an authenticated successor");
        };
        assert_eq!(descriptor.generation.get(), BASE + 1);
        assert_eq!(descriptor.parent, prior.stamp.digest);
        assert_eq!(descriptor.refs[0].digest, prior.roots.catalog.frame.digest);
        assert_eq!(descriptor.refs[2].digest, prior.roots.lifecycle.frame.digest);
        // The takeover rotates the predecessor pair. For a repaired tip the
        // original raw copy survives that rotation and must match exactly.
        if let Some((offset, bytes)) = damaged.filter(|_| point == "bank-full-tail-tip") {
            assert_eq!(reader_bytes[offset..offset + 4096], bytes);
        }
        let alloc = descriptor.refs[1].offset as usize;
        assert!(alloc < (f.size - LABEL_AREA_BYTES - budget.abandoned_prefix_bytes) as usize);
        assert_ne!(alloc as u64, prior.roots.allocator.offset);
        assert_ne!(reader_bytes[alloc..alloc + 4096], original[alloc..alloc + 4096]);
        let mut actual = vec![0; IMAGE_BYTES];
        device.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, image);
        write_under_pressure(&direct, FOLLOW, 0x86);
        direct.sync_all().unwrap();
        image[FOLLOW as usize..].fill(0x86);
        device.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, image);
        drop(direct);
        drop(device);
        stop_export(srv);
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let view = reader.recover_pool(BASE + 2).unwrap();
        assert_eq!(view.stamp().generation.get(), BASE + 2);
        assert_eq!(view.remaining_append_bytes(), 0);
        assert_eq!(view.read_volume(VOL, 0, IMAGE_BYTES).unwrap(), image);
        assert_eq!(view.read_volume_snapshot(VOL, SNAPSHOT, 0, IMAGE_BYTES).unwrap(), snapshot);
        assert_eq!(fs::read(pack).unwrap(), sealed);
        console(&format!("COLD-CHECKED {point} generation={} allocator={alloc} abandoned={}", BASE + 2, budget.abandoned_prefix_bytes));
        return;
    }

    fs::create_dir(&f.tier).unwrap();
    fs::set_permissions(&f.tier, fs::Permissions::from_mode(0o700)).unwrap();
    let vol = f.provision_with_slots(Some(2));
    let (_srv, _device, direct) = f.attach_with(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
        |cmd| {
            let offset = f.size - LABEL_AREA_BYTES + tidefs_canonical_frame::root_wire::slot_offset(BASE + 1);
            cmd.env("LD_PRELOAD", "/cut-before-seal.so")
                .env("TIDEFS_TEST_CUT_POINT", &point)
                .env("TIDEFS_TEST_CUT_SEAL", offset.to_string());
        },
    );
    direct.write_all_at(&Page([0x35; 4096]).0, 0).unwrap();
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    f.job("recycle-one", Some(token));
    let moved = f.wait("complete");
    f.snap(&"ab".repeat(16), token, moved["generation"].as_u64().unwrap());
    direct.write_all_at(&Page([0x74; 4096]).0, 0).unwrap();
    direct.write_all_at(&Page([0x51; 4096]).0, 8192).unwrap();
    assert_eq!(f.job("status", None)["generation"], BASE);
    assert!(tidefs_linux_fsverity::enforced(&File::open(pack).unwrap()).unwrap());
    for path in [Path::new("/member"), Path::new("/tier")] {
        File::open(path).unwrap().sync_all().unwrap();
    }
    fs::write("/run/bank-cut-prior", root(&f, BASE)).unwrap();
    direct.write_all_at(&Page([0xeb; 4096]).0, FOLLOW).unwrap();
    panic!("the unsealed write acknowledged before the cut");
}

use tidefs_canonical_frame::root_wire::Decoded;

fn decode(member: &[u8], at: usize, g: u64) -> Decoded {
    tidefs_canonical_frame::root_wire::decode(member[at..at + 4096].try_into().unwrap(), ID, g % 2,
        |bytes| *blake3::hash(bytes).as_bytes()).unwrap()
}

// A fresh VM receives these observations from the serial console, outside
// both disks under test. No fixture sync can make a product write durable.
fn allocation_reused(g: u64, member: &[u8], sources: &[usize]) -> Option<(usize, blake3::Hash)> {
    use tidefs_canonical_frame::root_wire::{self, Decoded};
    let at = root_wire::slot_offset(g) as usize;
    let sector = member[at..at + 4096].try_into().unwrap();
    let Decoded::Present { descriptor, .. } = root_wire::decode(sector, ID, g % 2, |bytes| {
        *blake3::hash(bytes).as_bytes()
    }).unwrap() else { panic!("write returned without a valid descriptor") };
    assert_eq!(descriptor.generation.get(), g);
    descriptor.refs.into_iter().find_map(|r| {
        let at = r.offset as usize;
        if r.allocation_generation.get() != g || !sources.contains(&at) {
            return None;
        }
        let hash = blake3::hash(&member[at..at + 4096]);
        assert_eq!(hash.as_bytes(), &r.digest);
        Some((at, hash))
    })
}

fn read_only_after_reuse(f: &Fixture, g: u64, digest: &str, pack: &Path, expected: &[u8]) {
    let command = |root: &str, with_pack: bool| {
        let mut cmd = export_command(&f.member, VOL, g, None);
        cmd.args(["--read-only", "--expected-root-digest", root]);
        if with_pack {
            cmd.arg("--authoritative-pack-dir").arg(&f.tier);
        }
        cmd
    };
    let before = fs::read(&f.member).unwrap();
    let sealed = fs::read(pack).unwrap();
    let meta = fs::metadata(pack).unwrap();
    expect_refused(command(digest, false), "UnsupportedBacking");
    expect_refused(command(&"00".repeat(32), true), "RootDigestMismatch");
    let withheld = pack.with_extension("withheld");
    fs::rename(pack, &withheld).unwrap();
    expect_refused(command(digest, true), "No such file or directory");
    assert!(!pack.exists());
    fs::rename(withheld, pack).unwrap();

    // Independently hold both shared locks while the real device opens.
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let (srv, device, sys) = wait_for_device(Server(command(digest, true).spawn().unwrap()), false);
    drop(reader);
    assert_eq!(fs::read_to_string(sys.join("ro")).unwrap().trim(), "1");
    let mut bytes = vec![0xff; expected.len()];
    device.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(bytes, expected);
    expect_refused(f.command(g, digest), "MemberBusy");
    // The device, not the independent reader, still owns the directory lock.
    let dir = File::open(&f.tier).unwrap();
    assert_eq!(unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, -1);
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EWOULDBLOCK));
    let path = Path::new("/dev").join(sys.file_name().unwrap());
    let error = OpenOptions::new().write(true).open(path)
        .and_then(|f| f.write_at(&[0x76; 4096], 0)).unwrap_err();
    assert!(matches!(error.raw_os_error(), Some(libc::EROFS | libc::EACCES | libc::EPERM)));
    drop(device);
    stop_export(srv);
    assert_eq!(unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    assert_eq!(fs::read(&f.member).unwrap(), before);
    assert_eq!(fs::metadata(pack).unwrap().ino(), meta.ino());
    assert_eq!(fs::read(pack).unwrap(), sealed);
    console("READ-ONLY-AUTHORITY-UNCHANGED");
}

fn cold_after_reuse(f: &Fixture, point: &str, digest: &str, pack: &Path) {
    let evidence = std::env::var("TIDEFS_TEST_PACK_REUSE").unwrap();
    let fields = evidence.split(':').collect::<Vec<_>>();
    let [source, inode, pack_hash, frame_hash, value] = fields.as_slice() else {
        panic!("invalid live reuse witness: {evidence}");
    };
    let source = source.parse::<u64>().unwrap();
    let inode = inode.parse::<u64>().unwrap();
    let value = value.parse::<u8>().unwrap();
    let g = 8 + u64::from(value);
    assert_eq!(fs::metadata(&f.member).unwrap().len(), f.size);
    assert_eq!(root(f, g), digest);
    let sealed = fs::read(pack).unwrap();
    assert_eq!(fs::metadata(pack).unwrap().ino(), inode);
    assert_eq!(blake3::hash(&sealed).to_hex().as_str(), *pack_hash);
    assert!(tidefs_linux_fsverity::enforced(&File::open(pack).unwrap()).unwrap());
    let mut image = [0; 4096];
    File::open(&f.member).unwrap().read_exact_at(&mut image, source).unwrap();
    assert_eq!(blake3::hash(&image).to_hex().as_str(), *frame_hash);

    let mut expected = [0; IMAGE_BYTES];
    expected[..4096].fill(0x98);
    expected[REUSE_OFFSET as usize..].fill(value);
    let mut snapshot = [0; IMAGE_BYTES];
    snapshot[..4096].fill(0x35);
    // Recover independently before writable attachment can repair or rotate.
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(g).unwrap();
    assert_eq!(view.stamp().generation.get(), g);
    assert_eq!(blake3::Hash::from_bytes(view.stamp().digest).to_hex().as_str(), digest);
    assert_eq!(view.read_volume(VOL, 0, IMAGE_BYTES).unwrap(), expected);
    assert_eq!(view.read_volume_snapshot(VOL, SNAPSHOT, 0, IMAGE_BYTES).unwrap(), snapshot);
    let roots = reader.recover_root(g).unwrap().roots;
    let reused = [roots.catalog, roots.allocator, roots.lifecycle].into_iter()
        .find(|r| r.offset == source).expect("new root did not use the former source");
    assert_eq!(reused.allocation_generation.get(), g);
    tidefs_canonical_frame::verify(&reused.frame, &image).unwrap();
    drop(view);
    drop(reader);
    read_only_after_reuse(f, g, digest, pack, &expected);

    let (srv, dev, direct) = f.attach(g, digest);
    let mut page = Page([0; 4096]);
    for (n, want) in expected.chunks_exact(4096).enumerate() {
        direct.read_exact_at(&mut page.0, n as u64 * 4096).unwrap();
        assert_eq!(&page.0[..], want);
    }
    write_under_pressure(&direct, 4096, 0x64);
    let end = f.job("status", None)["generation"].as_u64().unwrap();
    drop(direct);
    drop(dev);
    stop_export(srv);
    expected[4096..8192].fill(0x64);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(end).unwrap();
    assert_eq!(view.read_volume(VOL, 0, IMAGE_BYTES).unwrap(), expected);
    assert_eq!(view.read_volume_snapshot(VOL, SNAPSHOT, 0, IMAGE_BYTES).unwrap(), snapshot);
    assert_eq!(fs::metadata(pack).unwrap().ino(), inode);
    assert_eq!(fs::read(pack).unwrap(), sealed);
    console(&format!("COLD-CHECKED {point} generation={g} source={source} inode={inode} writes={value}"));
}

pub(super) fn write_under_pressure(direct: &File, offset: u64, value: u8) {
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        match direct.write_at(&Page([value; 4096]).0, offset) {
            Ok(4096) => return,
            Err(e) if e.raw_os_error() == Some(libc::ENOSPC) && Instant::now() < end => {
                thread::sleep(Duration::from_millis(10));
            }
            r => panic!("write {value} at {offset}: {r:?}"),
        }
    }
}

fn reuse_before_cut(f: &Fixture, point: &str, pack: &Path, direct: &File) -> u64 {
    let sealed = fs::read(pack).unwrap();
    let inode = fs::metadata(pack).unwrap().ino();
    let member = fs::read(&f.member).unwrap();
    let mut sources = Vec::new();
    for frame in sealed[4096..].chunks_exact(4096) {
        let mut matches = member.chunks_exact(4096).enumerate().filter(|(_, s)| *s == frame);
        sources.push(matches.next().unwrap().0 * 4096);
        assert!(matches.next().is_none());
    }
    assert!(!sources.is_empty());
    let rdev = direct.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let mut page = Page([0; 4096]);
    for value in 1..=96 {
        write_under_pressure(direct, REUSE_OFFSET, value);
        let g = 8 + u64::from(value);
        // A new root allocation (not necessarily user data) must use the
        // former slot. Mere disappearance of the old bytes proves less.
        let after = fs::read(&f.member).unwrap();
        assert_eq!(after.len(), member.len());
        let Some((source, frame_hash)) = allocation_reused(g, &after, &sources) else {
            continue;
        };
        assert_eq!(f.job("status", None)["generation"], g);
        assert_eq!(fs::read_to_string(seq).unwrap(), diskseq);
        direct.read_exact_at(&mut page.0, 0).unwrap();
        assert_eq!(page.0, [0x98; 4096]);
        direct.read_exact_at(&mut page.0, REUSE_OFFSET).unwrap();
        assert_eq!(page.0, [value; 4096]);
        assert_eq!(fs::metadata(pack).unwrap().ino(), inode);
        assert_eq!(fs::read(pack).unwrap(), sealed);
        let pack_hash = blake3::hash(&sealed);
        console(&format!("REUSED {point} {source}:{inode}:{pack_hash}:{frame_hash}:{value}"));
        return g;
    }
    panic!("no new root allocation in the packed source slots after 96 writes");
}

#[test]
#[ignore = "requires a freshly booted isolated VM with two dedicated ext4 scratch disks"]
fn two_disk_power() {
    let point = std::env::var("TIDEFS_TEST_PACK_POWER")
        .expect("run validation/pack-power in its isolated VM");
    let transition = point.strip_prefix("group-").unwrap_or(&point);
    let grouped = transition != point;
    assert!(matches!(transition, "prepared" | "renamed" | "published" | "reused"));
    let reuse = transition == "reused";
    let target = grouped.then_some(2);
    let final_name = if grouped {
        "tidefs-bank-0.tpack"
    } else {
        FINAL
    };
    let stage_name = if grouped {
        ".tidefs-bank-stage-0"
    } else {
        STAGE
    };
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("job.sock");
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let f = Fixture {
        _dir: tmp,
        member: "/member/data".into(),
        tier: "/tier/packs".into(),
        sock,
        size: 2 * LABEL_AREA_BYTES + (if reuse { 48 } else { 96 }) * 4096,
    };
    assert_ne!(
        fs::metadata("/member").unwrap().dev(),
        fs::metadata("/tier").unwrap().dev()
    );
    let cold = std::env::var("TIDEFS_TEST_POWER_DIGEST").ok();
    if let Some(digest) = cold {
        if reuse {
            cold_after_reuse(&f, &point, &digest, &f.tier.join(final_name));
            return;
        }
        let published = transition == "published";
        let g = if published { 8 } else { 7 };
        assert_eq!(root(&f, g), digest);
        let named = f.tier.join(final_name);
        let stage = f.tier.join(stage_name);
        assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 1);
        if transition == "prepared" {
            assert!(stage.exists() && !named.exists());
        } else if published {
            assert!(named.exists() && !stage.exists());
        }
        let original = if named.exists() {
            named.clone()
        } else {
            stage.clone()
        };
        let ino = fs::metadata(&original).unwrap().ino();
        let bytes = fs::read(&original).unwrap();
        assert_eq!(bytes.len(), if grouped { 12288 } else { 8192 });
        assert_eq!(&bytes[..8], b"TIDEPK01");
        let (srv, dev, direct) = f.attach(g, &digest);
        let mut page = Page([0; 4096]);
        direct.read_exact_at(&mut page.0, 0).unwrap();
        assert_eq!(page.0, [0x98; 4096]);
        let st = f.job("status", None);
        let token = st["instance"].as_str().unwrap();
        let mut end = g + 1;
        if !published {
            f.job_with_frames("recycle-one", Some(token), target);
            assert_eq!(f.wait("complete")["generation"], g + 2);
            end += 1;
        }
        assert_eq!(fs::metadata(&named).unwrap().ino(), ino);
        assert_eq!(fs::read(&named).unwrap(), bytes);
        assert!(!stage.exists());
        if grouped {
            f.job_with_frames("recycle-one", Some(token), target);
            end += 1;
            assert_eq!(f.wait("complete")["generation"], end);
            assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 1);
            assert_eq!(fs::read(&named).unwrap(), bytes);
        }
        direct.write_all_at(&Page([0x61; 4096]).0, 0).unwrap();
        direct.write_all_at(&Page([0x62; 4096]).0, 0).unwrap();
        end += 2;
        f.job_with_frames("recycle-one", Some(token), target);
        if grouped {
            end += 1;
            assert_eq!(f.wait("complete")["generation"], end);
            assert!(f.tier.join("tidefs-bank-1.tpack").exists());
        } else {
            assert_eq!(f.wait("blocked")["generation"], end);
        }
        assert_eq!(fs::metadata(&named).unwrap().ino(), ino);
        drop(direct);
        drop(dev);
        stop_export(srv);
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let v = reader.recover_pool(end).unwrap();
        let mut image = vec![0; 20480];
        image[..4096].fill(0x62);
        assert!(v.read_volume(VOL, 0, image.len()).unwrap() == image);
        image[..4096].fill(0x35);
        assert!(
            v.read_volume_snapshot(VOL, [0xab; 16], 0, image.len())
                .unwrap()
                == image
        );
        console(&format!(
            "COLD-CHECKED {point} generation={g} inode={ino} final={end}"
        ));
    } else {
        fs::create_dir(&f.tier).unwrap();
        fs::set_permissions(&f.tier, fs::Permissions::from_mode(0o700)).unwrap();
        let vol = if grouped {
            f.provision_with_slots(Some(2))
        } else {
            f.provision()
        };
        let (_srv, _dev, direct) = f.attach(
            vol["generation"].as_u64().unwrap(),
            vol["root_digest"].as_str().unwrap(),
        );
        direct.write_all_at(&Page([0x35; 4096]).0, 0).unwrap();
        let st = f.job("status", None);
        let token = st["instance"].as_str().unwrap();
        f.snap(&"ab".repeat(16), token, st["generation"].as_u64().unwrap());
        direct.write_all_at(&Page([0x98; 4096]).0, 0).unwrap();
        assert_eq!(f.job("status", None)["generation"], 7);
        // Persist fixture names before inducing the product transition. No
        // fixture sync after dispatch; the cold test depends on product barriers.
        for path in [Path::new("/member"), Path::new("/tier")] {
            File::open(path).unwrap().sync_all().unwrap();
        }
        let _gate = if !matches!(transition, "published" | "reused") {
            let c = Command::new("/gate")
                .arg(&f.tier)
                .arg(transition)
                .arg(if transition == "prepared" {
                    stage_name
                } else {
                    final_name
                })
                .spawn()
                .unwrap();
            wait_file("/run/gate-ready");
            Some(c)
        } else {
            None
        };
        f.job_with_frames("recycle-one", Some(token), target);
        let g = if matches!(transition, "published" | "reused") {
            assert_eq!(f.wait("complete")["generation"], 8);
            if reuse {
                reuse_before_cut(&f, &point, &f.tier.join(final_name), &direct)
            } else {
                8
            }
        } else {
            wait_file("/run/gate-hit");
            7
        };
        console(&format!("POWER-CUT {point} {}", root(&f, g)));
        loop {
            thread::park()
        }
    }
}
fn wait_file(path: &str) {
    let end = Instant::now() + Duration::from_secs(8);
    while !Path::new(path).exists() {
        assert!(Instant::now() < end, "timeout: {path}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires the isolated two-disk pack-power guest"]
fn coalesce_power() {
    let point = std::env::var("TIDEFS_TEST_PACK_POWER").unwrap();
    let retired = point == "coalesce-retired";
    let published = retired || point == "coalesce-published";
    assert!(published || point == "coalesce-renamed");
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let f = Fixture {
        sock: tmp.path().join("job.sock"),
        _dir: tmp,
        member: "/member/data".into(),
        tier: "/tier/packs".into(),
        size: 2 * LABEL_AREA_BYTES + 96 * 4096,
    };
    let dest = f.tier.join("tidefs-bank-2.tpack");
    let mut snapshot = vec![0; IMAGE_BYTES];
    snapshot[4096..8192].fill(0x11);
    let mut image = snapshot.clone();
    image[..4096].fill(0x22);
    image[8192..12288].fill(0x33);
    let tip = if retired { 12 } else if published { 11 } else { 10 };
    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        assert_eq!(root(&f, tip), digest);
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let view = reader.recover_pool(tip).unwrap();
        assert_eq!(view.stamp().generation.get(), tip);
        assert_eq!(view.read_volume(VOL, 0, image.len()).unwrap(), image);
        assert_eq!(view.read_volume_snapshot(VOL, SNAPSHOT, 0, snapshot.len()).unwrap(), snapshot);
        if retired {
            assert_eq!(view.read_volume_snapshot(VOL, [0xac; 16], 0, image.len()).unwrap(), image);
        }
        let stage = f.tier.join(".tidefs-bank-stage-2");
        let group = if published || dest.exists() {
            fs::read(&dest).unwrap()
        } else {
            fs::read(&stage).unwrap()
        };
        assert_eq!(group.len(), 3 * 4096);
        for ordinal in 0..2 {
            let src = f.tier.join(format!("tidefs-bank-{ordinal}.tpack"));
            if retired && ordinal == 0 {
                assert!(!src.exists());
                continue;
            }
            let bytes = fs::read(src).unwrap();
            assert_eq!(bytes.len(), 8192);
            let begin = (ordinal + 1) * 4096;
            assert_eq!(bytes[4096..], group[begin..begin + 4096]);
        }
        console(&format!("\nCOLD-CHECKED {point} generation={tip}"));
        return;
    }
    fs::create_dir(&f.tier).unwrap();
    fs::set_permissions(&f.tier, fs::Permissions::from_mode(0o700)).unwrap();
    let vol = f.provision_with_slots(Some(3));
    let (_srv, _dev, fd) = f.attach(vol["generation"].as_u64().unwrap(), vol["root_digest"].as_str().unwrap());
    let write = |offset, byte| fd.write_all_at(&Page([byte; 4096]).0, offset).unwrap();
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    write(4096, 0x11);
    f.snap(&"ab".repeat(16), token, f.job("status", None)["generation"].as_u64().unwrap());
    write(0, 0x22);
    f.job("recycle-one", Some(token));
    f.wait("complete");
    write(8192, 0x33);
    f.job("recycle-one", Some(token));
    assert_eq!(f.wait("complete")["generation"], 10);
    for path in [Path::new("/member"), Path::new("/tier")] {
        File::open(path).unwrap().sync_all().unwrap();
    }
    let _gate = if published {
        None
    } else {
        let c = Command::new("/gate").arg(&f.tier).arg("renamed").arg(dest.file_name().unwrap())
            .spawn().unwrap();
        wait_file("/run/gate-ready");
        Some(c)
    };
    f.job_with_frames("coalesce", Some(token), Some(2));
    if published {
        assert_eq!(f.wait("complete")["generation"], 11);
        if retired {
            f.snap(&"ac".repeat(16), token, 11);
            f.job("retire-one", Some(token));
            assert_eq!(f.wait("complete")["generation"], tip);
            assert!(!f.tier.join("tidefs-bank-0.tpack").exists());
        }
    } else {
        wait_file("/run/gate-hit");
    }
    console(&format!("\nPOWER-CUT {point} {}", root(&f, tip)));
    loop { thread::park(); }
}
