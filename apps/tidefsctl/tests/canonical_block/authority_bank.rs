// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::os::unix::fs::MetadataExt;

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn pack_move_can_publish_at_append_exhaustion_without_a_failed_write() {
    exercise_append_pressure(false);
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn pack_move_keeps_completion_after_a_no_space_write() {
    exercise_append_pressure(true);
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn allocation_requires_cleaned_pack_source_on_same_open_device() {
    use tidefs_canonical_frame::volume_wire::CHUNK;

    const CAPACITY: usize = 256 * 1024;
    const BRIDGE: u64 = 32768;
    const HOLE: u64 = 65536;
    const NEW_BYTES: usize = 17 * 4096;
    const NEW_FRAMES: u64 = (HOLE + NEW_BYTES as u64 - 1) / CHUNK - HOLE / CHUNK + 1 + 3;
    #[repr(align(4096))]
    struct Wide([u8; 128 * 1024]);

    let (control, control_volume) = Fixture::with_slots_and_capacity(36, Some(2), CAPACITY as u64);
    let (clean, clean_volume) = Fixture::with_slots_and_capacity(36, Some(2), CAPACITY as u64);
    let (control_owner, control_dev, control_fd) = control.attach(
        control_volume["generation"].as_u64().unwrap(),
        control_volume["root_digest"].as_str().unwrap(),
    );
    let (clean_owner, clean_dev, clean_fd) = clean.attach(
        clean_volume["generation"].as_u64().unwrap(),
        clean_volume["root_digest"].as_str().unwrap(),
    );
    let rdev = clean_fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let control_status = control.job("status", None);
    let clean_status = clean.job("status", None);
    let control_token = control_status["instance"].as_str().unwrap();
    let clean_token = clean_status["instance"].as_str().unwrap();
    let write = |fd: &File, at: u64, value: u8| {
        fd.write_all_at(&Page([value; 4096]).0, at).unwrap();
    };
    for (f, fd, token) in [
        (&control, &control_fd, control_token),
        (&clean, &clean_fd, clean_token),
    ] {
        write(fd, 0, 0x11);
        let g = f.job("status", None)["generation"].as_u64().unwrap();
        f.snap(&"09".repeat(16), token, g);
        write(fd, 0, 0x22);
        write(fd, 8192, 0x33);
        write(fd, 8192, 0x44);
    }
    let base = control.job("status", None)["generation"].as_u64().unwrap();
    assert_eq!(clean.job("status", None)["generation"], base);
    let identical = fs::read(&control.member).unwrap();
    assert_eq!(fs::read(&clean.member).unwrap(), identical);

    // Both arms spend the same three metadata frames and preserve every
    // logical byte. An ordinary zero write to a hole publishes metadata
    // but does not allocate data (unlike writing zeroes to a mapped row).
    write(&control_fd, 16384, 0);
    clean.job("recycle-one", Some(clean_token));
    assert_eq!(clean.wait("complete")["generation"], base + 1);
    assert_eq!(control.job("status", None)["generation"], base + 1);
    let pack = clean.tier.join("tidefs-bank-0.tpack");
    let sealed = fs::read(&pack).unwrap();
    let source = identical
        .chunks_exact(4096)
        .position(|p| p == &sealed[4096..])
        .unwrap()
        * 4096;

    // Age the old local row out of the clean arm's retained pair. The
    // identical bridge writes exhaust both append suffixes.
    write(&control_fd, BRIDGE, 0x55);
    write(&clean_fd, BRIDGE, 0x55);
    let cut = base + 2;
    assert_eq!(control.job("status", None)["generation"], cut);
    assert_eq!(clean.job("status", None)["generation"], cut);
    assert_eq!(fs::read(&clean.member).unwrap()[source..source + 4096], sealed[4096..]);

    let wide = Wide([0x66; 128 * 1024]);
    let refuse = |fd: &File, len: usize| {
        let e = fd.write_at(&wide.0[..len], HOLE).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENOSPC));
    };
    let scan = |f: &Fixture, fd: &File, token: &str| {
        let before = fs::read(&f.member).unwrap();
        // Even the complete scan cannot admit this larger request. It
        // yields a grant without running any foreground publication.
        refuse(fd, wide.0.len());
        let status = f.wait("complete");
        assert_eq!(status["generation"], cut);
        assert_eq!(status["paused"], false);
        assert_eq!(status["slots_examined"], 36);
        assert_eq!(fs::read(&f.member).unwrap(), before);
        assert_eq!(status["instance"], token);
        status["available_frames"].as_u64().unwrap()
    };
    let control_slots = scan(&control, &control_fd, control_token);
    let clean_slots = scan(&clean, &clean_fd, clean_token);
    // All grants matter: the control is exactly one short of the inline
    // map transaction (new data plus map, catalog and allocator).
    assert_eq!(control_slots + 1, NEW_FRAMES);
    assert_eq!(clean_slots, NEW_FRAMES);
    let control_before = fs::read(&control.member).unwrap();
    refuse(&control_fd, NEW_BYTES);
    assert_eq!(control.job("status", None)["generation"], cut);
    assert_eq!(fs::read(&control.member).unwrap(), control_before);
    assert_eq!(fs::read_dir(&control.tier).unwrap().count(), 0);

    assert_eq!(clean_fd.write_at(&wide.0[..NEW_BYTES], HOLE).unwrap(), NEW_BYTES);
    clean_fd.sync_all().unwrap();
    let published = clean.job("status", None);
    assert_eq!(published["generation"], cut + 1);
    assert_eq!(published["available_frames"], 0);
    assert_eq!(published["instance"], clean_token);
    assert_ne!(
        fs::read(&clean.member).unwrap()[source..source + 4096],
        sealed[4096..]
    );
    assert_eq!(fs::read_to_string(&seq).unwrap(), diskseq);

    let mut before = vec![0; CAPACITY];
    before[..4096].fill(0x22);
    before[8192..12288].fill(0x44);
    before[BRIDGE as usize..BRIDGE as usize + 4096].fill(0x55);
    let mut live = vec![0; CAPACITY];
    control_dev.read_exact_at(&mut live, 0).unwrap();
    assert_eq!(live, before);
    let mut after = before.clone();
    after[HOLE as usize..HOLE as usize + NEW_BYTES].fill(0x66);
    clean_dev.read_exact_at(&mut live, 0).unwrap();
    assert_eq!(live, after);

    let mut snapshot = vec![0; CAPACITY];
    snapshot[..4096].fill(0x11);
    for (f, mut owner, dev, fd, generation, expected) in [
        (control, control_owner, control_dev, control_fd, cut, before),
        (clean, clean_owner, clean_dev, clean_fd, cut + 1, after),
    ] {
        let digest = super::power::root(&f, generation);
        owner.0.kill().unwrap();
        assert_eq!(owner.0.wait().unwrap().signal(), Some(9));
        drop(fd);
        drop(dev);
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let view = reader.recover_pool(generation).unwrap();
        assert_eq!(view.stamp().generation.get(), generation);
        assert_eq!(
            blake3::Hash::from_bytes(view.stamp().digest).to_hex().as_str(),
            digest
        );
        for at in [0, 128 * 1024] {
            let end = at + 128 * 1024;
            assert_eq!(view.read_volume(VOL, at as u64, end - at).unwrap(), expected[at..end]);
            assert_eq!(
                view.read_volume_snapshot(VOL, [9; 16], at as u64, end - at).unwrap(),
                snapshot[at..end]
            );
        }
        if generation == cut + 1 {
            assert_eq!(fs::read(&pack).unwrap(), sealed);
        }
    }
    eprintln!("required clean: control {control_slots}, cleaned {clean_slots}; {NEW_BYTES} new bytes spent all clean grants and overwrote source {source} at generation {}", cut + 1);
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn recycle_bank_prefers_a_source_not_pinned_by_a_snapshot() {
    const HOLE: u64 = 16384;
    let (f, volume) = Fixture::with_slots(36, Some(2));
    let (mut owner, dev, fd) = f.attach(
        volume["generation"].as_u64().unwrap(),
        volume["root_digest"].as_str().unwrap(),
    );
    let stamp = f.job("status", None);
    let token = stamp["instance"].as_str().unwrap();
    let write = |at, value| fd.write_all_at(&Page([value; 4096]).0, at).unwrap();
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();

    write(0, 0x11);
    let g = f.job("status", None)["generation"].as_u64().unwrap();
    f.snap(&"09".repeat(16), token, g);
    write(0, 0x22);
    write(8192, 0x33);
    write(8192, 0x44);
    let g = f.job("status", None)["generation"].as_u64().unwrap();
    f.snap(&"0a".repeat(16), token, g);
    write(HOLE, 0);
    write(HOLE, 0);
    // Both zero writes published only metadata, so the exhausted suffix
    // forces this new, uncaptured row into a lower physical offset.
    super::power::write_under_pressure(&fd, HOLE, 0x55);
    let base = f.job("status", None)["generation"].as_u64().unwrap();
    let member = fs::read(&f.member).unwrap();
    let pack = f.tier.join("tidefs-bank-0.tpack");
    f.job("recycle-one", Some(token));
    let moved = f.wait("complete");
    assert_eq!(moved["generation"], base + 1);
    let sealed = fs::read(&pack).unwrap();
    let mut matching = member.chunks_exact(4096).enumerate()
        .filter(|(_, bytes)| *bytes == &sealed[4096..]);
    let (source, _) = matching.next().expect("missing local source");
    assert!(matching.next().is_none());
    let frame = &sealed[4096..];
    let ordinal = u64::from_le_bytes(frame[40..48].try_into().unwrap());
    eprintln!("bank moved local slot at {} ordinal {ordinal}", source * 4096);
    assert!(ordinal >= HOLE / tidefs_canonical_frame::volume_wire::CHUNK,
        "bank selected a row pinned by the second snapshot: ordinal {ordinal}");

    // Keep the entire moved payload live and exercise reuse while holding the
    // same writable file description; the 4096-aligned hole at 16384 does not
    // overlap writes at 0. If the source is still retained, it cannot change.
    let source = source * 4096;
    assert_eq!(fs::read(&f.member).unwrap()[source..source + 4096], sealed[4096..]);
    let mut last = 0;
    for value in 1..=64 {
        super::power::write_under_pressure(&fd, 0, value);
        last = value;
        if fs::read(&f.member).unwrap()[source..source + 4096] != sealed[4096..] {
            break;
        }
    }
    assert_ne!(fs::read(&f.member).unwrap()[source..source + 4096], sealed[4096..]);
    fd.sync_all().unwrap();
    assert_eq!(fs::read_to_string(seq).unwrap(), diskseq);
    let published = f.job("status", None);
    assert_eq!(published["instance"], token);
    let tip = published["generation"].as_u64().unwrap();
    let mut expected = vec![0; 20480];
    expected[..4096].fill(last);
    expected[8192..12288].fill(0x44);
    expected[HOLE as usize..].fill(0x55);
    let mut live = vec![0; expected.len()];
    dev.read_exact_at(&mut live, 0).unwrap();
    assert_eq!(live, expected);

    owner.0.kill().unwrap();
    assert_eq!(owner.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(tip).unwrap();
    assert_eq!(view.stamp().generation.get(), tip);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    expected[HOLE as usize..].fill(0);
    expected[..4096].fill(0x22);
    assert_eq!(view.read_volume_snapshot(VOL, [10; 16], 0, expected.len()).unwrap(), expected);
    expected[..4096].fill(0x11);
    expected[8192..12288].fill(0);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    assert_eq!(fs::read(&pack).unwrap(), sealed);
    eprintln!("snapshot-aware move: reused {source} after {last} writes and recovered both snapshots at {tip}");
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn full_bank_finishes_a_move_into_an_existing_group() {
    let (f, volume) = Fixture::with_slots(64, Some(2));
    let (mut owner, dev, fd) = f.attach(
        volume["generation"].as_u64().unwrap(),
        volume["root_digest"].as_str().unwrap(),
    );
    let initial = f.job("status", None);
    let token = initial["instance"].as_str().unwrap();
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let write = |at, value| fd.write_all_at(&Page([value; 4096]).0, at).unwrap();

    write(12288, 0x12);
    let g = f.job("status", None)["generation"].as_u64().unwrap();
    f.snap(&"09".repeat(16), token, g);
    write(0, 0x22);
    let first = f.tier.join("tidefs-bank-0.tpack");
    f.job_with_frames("compact-one", Some(token), Some(2));
    assert_eq!(f.wait("complete")["generation"], g + 3);
    let group = fs::read(&first).unwrap();
    assert_eq!(group.len(), 3 * 4096);
    assert_eq!(u64::from_le_bytes(group[8192 + 40..8192 + 48].try_into().unwrap()), 0);

    write(8192, 0x44);
    f.job("compact-one", Some(token));
    assert_eq!(f.wait("complete")["generation"], g + 5);
    write(16384, 0x55);
    let cut = g + 6;
    assert_eq!(f.job("status", None)["generation"], cut);
    let second = f.tier.join("tidefs-bank-1.tpack");
    let packs = [first, second].map(|path| {
        let held = File::open(&path).unwrap();
        let sealed = fs::read(&path).unwrap();
        (path, held, sealed)
    });
    let before = fs::read(&f.member).unwrap();
    let mut matching = before.chunks_exact(4096).enumerate()
        .filter(|(_, bytes)| *bytes == &group[8192..]);
    let source = matching.next().expect("group's still-local frame").0 * 4096;
    assert!(matching.next().is_none());

    f.job("recycle-one", Some(token));
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        let status = f.job("status", None);
        match status["state"].as_str() {
            Some("complete") => {
                assert_eq!(status["generation"], cut + 1);
                assert_eq!(status["instance"], token);
                break;
            }
            Some("pending" | "running") if Instant::now() < end => thread::sleep(Duration::from_millis(5)),
            _ => panic!("a verified group had the missing destination: {status}"),
        }
    }
    assert_eq!(fs::read(&f.member).unwrap()[source..source + 4096], group[8192..]);
    assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 2);
    let mut last = 0;
    for value in 1..=64 {
        super::power::write_under_pressure(&fd, 16384, value);
        last = value;
        if fs::read(&f.member).unwrap()[source..source + 4096] != group[8192..] {
            break;
        }
    }
    assert_ne!(fs::read(&f.member).unwrap()[source..source + 4096], group[8192..]);
    let mut expected = vec![0; 20480];
    expected[..4096].fill(0x22);
    expected[8192..12288].fill(0x44);
    expected[12288..16384].fill(0x12);
    expected[16384..].fill(last);
    fd.sync_all().unwrap();
    let mut live = vec![0; expected.len()];
    dev.read_exact_at(&mut live, 0).unwrap();
    assert_eq!(live, expected);
    assert_eq!(fs::read_to_string(seq).unwrap(), diskseq);
    let tip = f.job("status", None)["generation"].as_u64().unwrap();

    owner.0.kill().unwrap();
    assert_eq!(owner.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(tip).unwrap();
    assert_eq!(view.stamp().generation.get(), tip);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    expected.fill(0);
    expected[12288..16384].fill(0x12);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    for (path, held, sealed) in packs {
        assert_eq!(held.metadata().unwrap().ino(), fs::metadata(&path).unwrap().ino());
        assert_eq!(fs::read(path).unwrap(), sealed);
    }
    eprintln!("full bank: existing group released source {source}, reused after {last} writes, exact cold images at {tip}");
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity and project quotas"]
fn retire_then_allocate_at_authoritative_tier_limit() {
    let quota_tool = std::env::var_os("TIDEFS_TEST_QUOTA_TOOL").unwrap();
    let quota_device = std::env::var_os("TIDEFS_TEST_QUOTA_DEVICE").unwrap();
    let (f, volume) = Fixture::with_slots(64, Some(2));
    let attr = Command::new("chattr")
        .args(["-p", "91", "+P"])
        .arg(&f.tier)
        .status()
        .unwrap();
    assert!(attr.success());
    let quota = |limit: Option<String>| -> (u64, u64) {
        let out = Command::new(&quota_tool)
            .arg(&quota_device)
            .arg("91")
            .args(limit)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let s = String::from_utf8(out.stdout).unwrap();
        let mut fields = s.split_whitespace().map(|n| n.parse().unwrap());
        (fields.next().unwrap(), fields.next().unwrap())
    };
    let (mut owner, dev, fd) = f.attach(
        volume["generation"].as_u64().unwrap(),
        volume["root_digest"].as_str().unwrap(),
    );
    let caps = fs::read_to_string(format!("/proc/{}/status", owner.0.id())).unwrap();
    let effective = u64::from_str_radix(
        caps.lines().find_map(|s| s.strip_prefix("CapEff:\t")).unwrap(), 16,
    ).unwrap();
    assert_eq!(effective & (1 << 24), 0, "owner can bypass ext4 quotas");
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    let job = |want| {
        f.job("recycle-one", Some(token));
        f.wait(want)["generation"].as_u64().unwrap()
    };
    let write = |v| fd.write_all_at(&Page([v; 4096]).0, 0).unwrap();
    let old_name = f.tier.join("tidefs-bank-0.tpack");
    let other_name = f.tier.join("tidefs-bank-1.tpack");
    write(0x11);
    let first = job("complete");
    let old = File::open(&old_name).unwrap();
    let sealed = fs::read(&old_name).unwrap();
    let (_, charged) = quota(None);
    assert_eq!(charged % 1024, 0);
    let limit = charged / 1024;
    assert_eq!(quota(Some(limit.to_string())), (limit, charged));

    write(0x22);
    assert_eq!(job("failed"), first + 1);
    // The vacant slot gets a quota refusal, but the predecessor is still live.
    assert_eq!(old.metadata().unwrap().nlink(), 1);
    assert_eq!(quota(None), (limit, charged));
    assert!(!other_name.exists());
    f.snap(&"09".repeat(16), token, first + 1);
    write(0x33);
    let cut = first + 3;
    let before = fs::read(&f.member).unwrap();
    assert_eq!(job("failed"), cut);
    assert_eq!(old.metadata().unwrap().nlink(), 0, "vacant slot hid a safely retireable pack");
    let mut held = vec![0; sealed.len()];
    old.read_exact_at(&mut held, 0).unwrap();
    assert_eq!(held, sealed);
    assert_eq!(quota(None), (limit, charged));
    assert_eq!(fs::read(&f.member).unwrap(), before);
    assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 0);

    drop(old);
    let (_, released) = quota(None);
    assert!(released < charged);
    assert_eq!(job("complete"), cut + 1);
    assert_eq!(quota(None), (limit, charged));
    let names = fs::read_dir(&f.tier).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(names.len(), 1);
    let new_pack = fs::read(names[0].path()).unwrap();
    assert_ne!(new_pack, sealed);
    assert_eq!(fs::read_to_string(seq).unwrap(), diskseq);
    assert_eq!(f.job("status", None)["instance"], token);
    fd.sync_all().unwrap();
    let mut expected = vec![0; 20480];
    expected[..4096].fill(0x33);
    let mut live = vec![0; expected.len()];
    dev.read_exact_at(&mut live, 0).unwrap();
    assert_eq!(live, expected);

    owner.0.kill().unwrap();
    assert_eq!(owner.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(cut + 1).unwrap();
    assert_eq!(view.stamp().generation.get(), cut + 1);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    expected[..4096].fill(0x22);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    eprintln!("same limit {limit} KiB: charged {charged}, after pin closed {released}, new pack and exact cold images at {}", cut + 1);
}

fn exercise_append_pressure(queued_pressure: bool) {
    use tidefs_canonical_frame::{leaf_wire::Tree, root_wire::{self, Decoded}, HEADER_BYTES};

    // Genesis and create take six frames, the four writes take five each
    // (4096 bytes span two payload frames), and capture takes two. The
    // second case leaves just enough append room for a move without a scan.
    let (f, vol) = Fixture::with_slots(if queued_pressure { 31 } else { 28 }, Some(2));
    let (mut owner, dev, fd) = f.attach(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
    );
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let initial = f.job("status", None);
    let token = initial["instance"].as_str().unwrap();
    let write = |at, value| {
        fd.write_all_at(&Page([value; 4096]).0, at)
            .unwrap_or_else(|e| panic!("initial write {value:#x} at {at}: {e}"));
    };
    write(0, 0x11);
    let g = f.job("status", None)["generation"].as_u64().unwrap();
    f.snap(&"09".repeat(16), token, g);
    write(0, 0x22);
    write(8192, 0x33);
    write(8192, 0x44);
    let before = f.job("status", None);
    assert_eq!(before["slots_examined"], 0);
    assert_eq!(before["available_frames"], 0);
    let g = before["generation"].as_u64().unwrap();
    let member = fs::read(&f.member).unwrap();
    let at = root_wire::slot_offset(g) as usize;
    let Decoded::Present { descriptor, .. } = root_wire::decode(
        member[at..at + 4096].try_into().unwrap(), ID, g % 2, |b| *blake3::hash(b).as_bytes(),
    ).unwrap() else { panic!("missing held root") };
    assert_eq!(descriptor.generation.get(), g);
    let r = descriptor.refs[1];
    let at = r.offset as usize;
    let frame = &member[at..at + 4096];
    assert_eq!(blake3::hash(frame).as_bytes(), &r.digest);
    if !queued_pressure {
        let end = HEADER_BYTES + Tree::Free.header(0).unwrap().len();
        assert!(Tree::Free.rows(&frame[HEADER_BYTES..end]).unwrap().next().is_none());
    } else {
        f.job("pause", Some(token));
    }

    f.job("recycle-one", Some(token));
    if queued_pressure {
        let refused = fd.write_at(&Page([0xfd; 4096]).0, 16384).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(libc::ENOSPC));
        assert_eq!(f.job("status", None)["generation"], g);
        assert_eq!(fs::read(&f.member).unwrap(), member);
        f.job("resume", Some(token));
        // Wait for publication, not for the transient job state. Poll through
        // multiple worker ticks: the old walk cleared the completed result.
        let end = Instant::now() + Duration::from_secs(8);
        while f.job("status", None)["generation"] == g {
            assert!(Instant::now() < end, "pack move did not publish");
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(250));
        let status = f.job("status", None);
        assert_eq!(status["state"], "complete", "{status}");
        assert_eq!(status["dispatches"], 1, "stale allocation scan ran: {status}");
        assert_eq!(status["slots_examined"], 0, "move had append room");
    }
    let moved = f.wait("complete");
    assert_eq!(moved["generation"], g + 1);
    if !queued_pressure {
        assert!(moved["slots_examined"].as_u64().unwrap() >= 3);
    }
    let pack = f.tier.join("tidefs-bank-0.tpack");
    let sealed = fs::read(&pack).unwrap();
    let source = member.chunks_exact(4096).position(|p| p == &sealed[4096..]).unwrap() * 4096;
    assert_eq!(fs::read(&f.member).unwrap()[source..source + 4096], sealed[4096..]);

    // The move is still protected by its predecessor. Subsequent requests
    // advance the same owner and must eventually reuse this exact offset.
    let mut image = vec![0; 20480];
    image[..4096].fill(0x22);
    image[8192..12288].fill(0x44);
    let mut count = 0;
    for value in 1..=64 {
        super::power::write_under_pressure(&fd, 16384, value);
        image[16384..].fill(value);
        count += 1;
        if fs::read(&f.member).unwrap()[source..source + 4096] != sealed[4096..] {
            break;
        }
    }
    assert_ne!(fs::read(&f.member).unwrap()[source..source + 4096], sealed[4096..]);
    assert_eq!(fs::read_to_string(seq).unwrap(), diskseq);
    let mut live = vec![0; image.len()];
    dev.read_exact_at(&mut live, 0).unwrap();
    assert_eq!(live, image);
    let tip = g + 1 + count;
    assert_eq!(f.job("status", None)["generation"], tip);
    owner.0.kill().unwrap();
    assert_eq!(owner.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(tip).unwrap();
    assert_eq!(view.read_volume(VOL, 0, image.len()).unwrap(), image);
    image.fill(0);
    image[..4096].fill(0x11);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, image.len()).unwrap(), image);
    eprintln!("bank exhaustion: {count} writes, member offset {source} overwritten on original diskseq, cold live and snapshot exact at {tip}");
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn snapshot_pins_first_slot_while_second_recycles_on_one_direct_fd() {
    exercise(false, BankFault::None)
}
#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn snapshot_only_page_pins_entire_group_while_other_pack_turns_over() {
    exercise(true, BankFault::None)
}
#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn retired_bank_slot_retries_sync_on_the_same_writer() {
    exercise(false, BankFault::RetirementSync)
}
#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn incompatible_stage_does_not_hide_an_owned_unmarked_bank_slot() {
    exercise(false, BankFault::UnrelatedStage)
}
#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn incompatible_destination_stage_preserves_the_pack_until_retry() {
    exercise(false, BankFault::DestinationStage)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum BankFault {
    None,
    RetirementSync,
    UnrelatedStage,
    DestinationStage,
}
fn exercise(grouped: bool, fault: BankFault) {
    let obstructed = fault == BankFault::UnrelatedStage;
    let (f, vol) = Fixture::with_slots(192, Some(if obstructed { 3 } else { 2 }));
    let stage = f.tier.join(".tidefs-bank-stage-2");
    let unrelated = [0x73; 8192];
    let foreign = obstructed.then(|| {
        fs::write(&stage, unrelated).unwrap();
        File::open(&stage).unwrap()
    });
    let notice = f._dir.path().join("retirement-sync-failed");
    let retiring = f._dir.path().join("retiring-pack");
    let (mut srv, dev, fd) = f.attach_with(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
        |cmd| {
            if fault == BankFault::RetirementSync {
                cmd.env("LD_PRELOAD", pack_fault_library(f._dir.path()))
                    .env("TIDEFS_TEST_AUX_PACK_DIR", f.tier.canonicalize().unwrap())
                    .env("TIDEFS_TEST_AUX_PACK_FAULT", &notice)
                    .env("TIDEFS_TEST_AUX_RETIRING_PACK", &retiring);
            }
        },
    );
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let st = f.job("status", None);
    let token = st["instance"].as_str().unwrap();
    let job = |want| {
        f.job_with_frames("recycle-one", Some(token), grouped.then_some(2));
        f.wait(want)["generation"].as_u64().unwrap()
    };
    let write = |v| fd.write_all_at(&Page([v; 4096]).0, 0).unwrap();
    let zero = f.tier.join("tidefs-bank-0.tpack");
    let one = f.tier.join("tidefs-bank-1.tpack");
    write(0x11);
    let captured = job("complete");
    assert!(!one.exists());
    let first = fs::read(&zero).unwrap();
    let inode = fs::metadata(&zero).unwrap().ino();
    f.snap(&"09".repeat(16), token, captured);
    assert_eq!(first.len(), if grouped { 12288 } else { 8192 });
    if grouped {
        let mut ords =
            [4096, 8192].map(|i| u64::from_le_bytes(first[i + 40..i + 48].try_into().unwrap()));
        ords.sort();
        assert_eq!(ords, [0, 1]);
        // The snapshot captured after just the first row moved. Publish the
        // other row separately, without creating or replacing either pack.
        assert_eq!(job("complete"), captured + 2);
        assert!(!one.exists());
        assert_eq!(fs::metadata(&zero).unwrap().ino(), inode);
        let mut p = Page([0; 4096]);
        fd.read_exact_at(&mut p.0, 0).unwrap();
        assert_eq!(p.0, [0x11; 4096]);
    }
    write(0x22);
    write(0x33);
    let prior = fs::read(&f.member).unwrap();
    let mut g = job("complete");
    let second = fs::read(&one).unwrap();
    let sources: Vec<_> = prior
        .chunks_exact(4096)
        .enumerate()
        .filter(|(_, b)| *b == &second[4096..8192])
        .map(|(i, _)| i * 4096)
        .collect();
    assert_eq!(sources.len(), 1);
    let source = sources[0];
    assert_eq!(
        &fs::read(&f.member).unwrap()[source..source + 4096],
        &second[4096..8192]
    );
    for i in 0..8u8 {
        let held = File::open(&one).unwrap();
        write(0x50 + i);
        let refusal = if obstructed { "failed" } else { "blocked" };
        let before = obstructed.then(|| fs::read(&f.member).unwrap());
        assert_eq!(job(refusal), g + 1);
        if let Some(before) = before {
            assert_eq!(fs::read(&f.member).unwrap(), before);
        }
        assert_eq!(
            held.metadata().unwrap().ino(),
            fs::metadata(&one).unwrap().ino()
        );
        write(0x60 + i);
        if obstructed && i == 0 {
            let before = fs::read(&f.member).unwrap();
            f.job("compact-one", Some(token));
            assert_eq!(f.wait("failed")["generation"], g + 2);
            assert_eq!(fs::read(&f.member).unwrap(), before);
            assert_eq!(fs::metadata(&one).unwrap().ino(), held.metadata().unwrap().ino());
            eprintln!("bank: unrelated stage and retained predecessor refused as expected; retrying explicit recycle at {}", g + 2);
        }
        if fault == BankFault::DestinationStage && i == 0 {
            let stage = f.tier.join(".tidefs-bank-stage-1");
            fs::write(&stage, unrelated).unwrap();
            let foreign = File::open(&stage).unwrap();
            let prior_member = fs::read(&f.member).unwrap();
            let prior_pack = fs::read(&one).unwrap();
            assert_eq!(job("failed"), g + 2);
            assert_eq!(
                held.metadata().unwrap().nlink(), 1,
                "retired before checking its replacement stage"
            );
            assert_eq!(fs::metadata(&one).unwrap().ino(), held.metadata().unwrap().ino());
            assert_eq!(fs::read(&one).unwrap(), prior_pack);
            assert_eq!(fs::read(&zero).unwrap(), first);
            assert_eq!(fs::metadata(&stage).unwrap().ino(), foreign.metadata().unwrap().ino());
            assert_eq!(fs::read(&stage).unwrap(), unrelated);
            assert!(!tidefs_linux_fsverity::enforced(&foreign).unwrap());
            assert_eq!(fs::read(&f.member).unwrap(), prior_member);
            let mut observed = Page([0; 4096]);
            fd.read_exact_at(&mut observed.0, 0).unwrap();
            assert_eq!(observed.0, [0x60; 4096]);
            fs::remove_file(stage).unwrap();
        }
        if fault == BankFault::RetirementSync && i == 0 {
            std::os::unix::fs::symlink(&one, &retiring).unwrap();
            assert_eq!(job("failed"), g + 2);
            assert!(notice.exists() && !one.exists());
            assert_eq!(held.metadata().unwrap().nlink(), 0);
            assert_eq!(fs::read(&zero).unwrap(), first);
            let stopped = fs::read(&f.member).unwrap();
            let mut live = Page([0; 4096]);
            fd.read_exact_at(&mut live.0, 0).unwrap();
            assert_eq!(live.0, [0x60; 4096]);

            fs::write(&one, b"foreign inode").unwrap();
            let foreign = fs::metadata(&one).unwrap().ino();
            assert_eq!(job("failed"), g + 2);
            assert_eq!(fs::metadata(&one).unwrap().ino(), foreign);
            assert_eq!(fs::read(&one).unwrap(), b"foreign inode");
            assert_eq!(fs::read(&f.member).unwrap(), stopped);
            fs::remove_file(&one).unwrap();

            f.job("recycle-one", Some(token));
            let end = Instant::now() + Duration::from_secs(8);
            loop {
                let status = f.job("status", None);
                match status["state"].as_str() {
                    Some("complete") => {
                        assert_eq!(status["generation"], g + 3);
                        break;
                    }
                    Some("pending") if Instant::now() < end => thread::sleep(Duration::from_millis(5)),
                    _ => panic!("retirement retry did not publish on the original attachment: {status}"),
                }
            }
        } else {
            assert_eq!(job("complete"), g + 3);
        }
        g += 3;
        assert_eq!(held.metadata().unwrap().nlink(), 0);
        assert_ne!(
            held.metadata().unwrap().ino(),
            fs::metadata(&one).unwrap().ino()
        );
        assert_eq!(fs::metadata(&zero).unwrap().ino(), inode);
        assert_eq!(fs::read(&zero).unwrap(), first);
        if let Some(foreign) = &foreign {
            assert_eq!(fs::metadata(&stage).unwrap().ino(), foreign.metadata().unwrap().ino());
            assert_eq!(fs::read(&stage).unwrap(), unrelated);
            assert!(!tidefs_linux_fsverity::enforced(foreign).unwrap());
            assert!(!f.tier.join("tidefs-bank-2.tpack").exists());
        }
        assert_eq!(fs::read_dir(&f.tier).unwrap().count(), if obstructed { 3 } else { 2 });
    }
    let mut retries = 0;
    let mut page = Page([0; 4096]);
    for i in 1..=96u8 {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            match fd.write_at(&Page([i; 4096]).0, 16384) {
                Ok(4096) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) && Instant::now() < end => {
                    retries += 1;
                    thread::sleep(Duration::from_millis(10));
                }
                other => panic!("churn: {other:?}"),
            }
        }
        fd.read_exact_at(&mut page.0, 0).unwrap();
        assert_eq!(page.0, [0x67; 4096]);
    }
    assert!(retries > 0);
    let tip = f.job("status", None)["generation"].as_u64().unwrap();
    assert_eq!(tip, g + 96);
    assert_eq!(fs::read_to_string(&seq).unwrap(), diskseq);
    let after = fs::read(&f.member).unwrap();
    assert_eq!(after.len(), f.size as usize);
    assert_ne!(&after[source..source + 4096], &second[4096..8192]);
    assert!(!after.chunks_exact(4096).any(|s| s == &second[4096..8192]));
    srv.0.kill().unwrap();
    assert_eq!(srv.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let slot = ((tip % 2 + 1) * 4096 + 4064) as usize;
    let digest = blake3::Hash::from_bytes(after[slot..slot + 32].try_into().unwrap());
    let refuse = |why| {
        let mut cmd = export_command(&f.member, VOL, tip, None);
        cmd.arg("--expected-root-digest")
            .arg(digest.to_hex().as_str())
            .arg("--authoritative-pack-dir")
            .arg(&f.tier);
        expect_refused(cmd, why);
        assert!(fs::read(&f.member).unwrap() == after);
    };
    let held = f._dir.path().join("withheld");
    if grouped {
        // A correctly sealed pack with the right owner and one genuine page
        // cannot substitute for the page referenced only by the snapshot.
        fs::rename(&zero, &held).unwrap();
        let mut single = first[..4096].to_vec();
        single[8..12].copy_from_slice(&1u32.to_le_bytes());
        single[48..80].copy_from_slice(blake3::hash(&first[8192..]).as_bytes());
        single.extend_from_slice(&first[8192..]);
        fs::write(&zero, &single).unwrap();
        tidefs_linux_fsverity::enable(&File::open(&zero).unwrap()).unwrap();
        refuse("InvalidPack");
        fs::remove_file(&zero).unwrap();
        fs::rename(&held, &zero).unwrap();
    }
    for path in [&zero, &one] {
        fs::rename(path, &held).unwrap();
        refuse("No such file");
        fs::rename(&held, path).unwrap();
    }
    fs::rename(&zero, &held).unwrap();
    fs::rename(&one, &zero).unwrap();
    fs::rename(&held, &one).unwrap();
    refuse("InvalidPack");
    fs::rename(&zero, &held).unwrap();
    fs::rename(&one, &zero).unwrap();
    fs::rename(&held, &one).unwrap();
    let r = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let v = r
        .recover_pool(tidefs_local_member::RootExpectation {
            minimum_generation: tip,
            expected_digest: Some(*digest.as_bytes()),
        })
        .unwrap();
    let mut img = vec![0; 20480];
    img[..4096].fill(0x67);
    img[16384..].fill(96);
    assert!(v.read_volume(VOL, 0, img.len()).unwrap() == img);
    img.fill(0);
    img[..4096].fill(0x11);
    assert!(v.read_volume_snapshot(VOL, [9; 16], 0, img.len()).unwrap() == img);
    eprintln!("bank: grouped={grouped} snapshot pinned slot 0, slot 1 replaced eight times, source offset {source} reused; 96 writes, {retries} refusals on same FD; cold live and snapshot exact at {tip}");
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn owned_stage_can_be_replaced_after_the_live_cut_advances() {
    retry_owned_stage(None)
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn owned_stage_after_prepare_sync_error_is_not_inherited() {
    retry_owned_stage(Some("TIDEFS_TEST_AUX_PACK_SYNC_FAULT"))
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn owned_stage_survives_first_post_link_identity_error() {
    retry_owned_stage(Some("TIDEFS_TEST_AUX_PACK_STAGE_ID_FAULT"))
}

#[test]
#[ignore = "requires isolated Linux ublk and permission to mount a private ext4 tier"]
fn owned_stage_does_not_hold_tier_writable_after_identity_error() {
    exercise_stage_retry(Some("TIDEFS_TEST_AUX_PACK_STAGE_ID_FAULT"), true)
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn owned_stage_can_change_width_at_the_same_root() {
    let (f, vol) = Fixture::with_slots(192, Some(2));
    let stage = f.tier.join(".tidefs-bank-stage-1");
    let notice = f._dir.path().join("stage-width-eio");
    let (mut srv, dev, fd) = f.attach_with(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
        |cmd| {
            cmd.env("LD_PRELOAD", pack_fault_library(f._dir.path()))
                .env("TIDEFS_TEST_AUX_PACK_DIR", f.tier.canonicalize().unwrap())
                .env("TIDEFS_TEST_AUX_PACK_STAGE_ID_FAULT", "1")
                .env("TIDEFS_TEST_PACK_STAGE", &stage)
                .env("TIDEFS_TEST_AUX_PACK_FAULT", &notice);
        },
    );
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    let recycle = |frames| f.job_with_frames("recycle-one", Some(token), frames);
    let zero = f.tier.join("tidefs-bank-0.tpack");
    let one = f.tier.join("tidefs-bank-1.tpack");
    fd.write_all_at(&Page([0x11; 4096]).0, 0).unwrap();
    recycle(None);
    let captured = f.wait("complete")["generation"].as_u64().unwrap();
    f.snap(&"09".repeat(16), token, captured);
    let pinned = fs::read(&zero).unwrap();
    fd.write_all_at(&Page([0x33; 4096]).0, 0).unwrap();
    fd.sync_data().unwrap();
    recycle(None);
    let failed = f.wait("failed");
    let cut = failed["generation"].as_u64().unwrap();
    assert_eq!(cut, captured + 2);
    assert!(notice.exists() && !one.exists());
    let held = File::open(&stage).unwrap();
    assert_eq!(held.metadata().unwrap().len(), 8192);
    let before = fs::read(&f.member).unwrap();

    // Changing width on this cut must not authorize unlink of a substitute.
    let moved = f.tier.join("held-stage");
    fs::rename(&stage, &moved).unwrap();
    fs::write(&stage, b"foreign stage").unwrap();
    recycle(Some(2));
    assert_eq!(f.wait("failed")["generation"], cut);
    assert_eq!(fs::read(&stage).unwrap(), b"foreign stage");
    assert_eq!(fs::read(&f.member).unwrap(), before);
    fs::remove_file(&stage).unwrap();
    fs::rename(&moved, &stage).unwrap();

    recycle(Some(2));
    let end = Instant::now() + Duration::from_secs(8);
    let published = loop {
        let status = f.job("status", None);
        match status["state"].as_str() {
            Some("complete") => break status["generation"].as_u64().unwrap(),
            Some("pending") if Instant::now() < end => thread::sleep(Duration::from_millis(5)),
            _ => panic!("a new width could not replace the owned stage at the same root: {status}"),
        }
    };
    assert_eq!(published, cut + 1);
    assert_eq!(held.metadata().unwrap().nlink(), 0);
    assert!(!stage.exists());
    let replacement = fs::read(&one).unwrap();
    assert_eq!(replacement.len(), 12288);
    assert!(tidefs_linux_fsverity::enforced(&File::open(&one).unwrap()).unwrap());
    assert_eq!(fs::read(&zero).unwrap(), pinned);
    let mut sources = before.chunks_exact(4096).enumerate()
        .filter(|(_, b)| *b == &replacement[4096..8192]);
    let source = sources.next().unwrap().0 * 4096;
    assert!(sources.next().is_none());
    let mut page = Page([0; 4096]);
    for value in 1..=96 {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            match fd.write_at(&Page([value; 4096]).0, 16384) {
                Ok(4096) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) && Instant::now() < end => {
                    thread::sleep(Duration::from_millis(10));
                }
                other => panic!("churn: {other:?}"),
            }
        }
        fd.read_exact_at(&mut page.0, 0).unwrap();
        assert_eq!(page.0, [0x33; 4096]);
    }
    assert_eq!(fs::read_to_string(&seq).unwrap(), diskseq);
    let tip = f.job("status", None)["generation"].as_u64().unwrap();
    assert_eq!(tip, published + 96);
    let after = fs::read(&f.member).unwrap();
    assert_eq!(after.len(), before.len());
    assert_ne!(&after[source..source + 4096], &replacement[4096..8192]);
    srv.0.kill().unwrap();
    assert_eq!(srv.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(tip).unwrap();
    let mut expected = [0; 20480];
    expected[..4096].fill(0x33);
    expected[16384..].fill(96);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    expected[..4096].fill(0x11);
    expected[16384..].fill(0);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    eprintln!("same-root width retry: source offset {source} reused on the original device; cold bytes exact at {tip}");
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn inherited_stage_does_not_hide_an_empty_bank_slot() {
    exercise_inherited_stage(false)
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn inherited_stage_with_different_body_does_not_hide_an_empty_bank_slot() {
    exercise_inherited_stage(true)
}

fn exercise_inherited_stage(damage_body: bool) {
    let (f, vol) = Fixture::with_slots(192, Some(2));
    let stage = f.tier.join(".tidefs-bank-stage-0");
    let notice = f._dir.path().join("inherited-stage-eio");
    let (original, dev, fd) = f.attach_with(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
        |cmd| {
            cmd.env("LD_PRELOAD", pack_fault_library(f._dir.path()))
                .env("TIDEFS_TEST_AUX_PACK_DIR", f.tier.canonicalize().unwrap())
                .env("TIDEFS_TEST_AUX_PACK_STAGE_ID_FAULT", "1")
                .env("TIDEFS_TEST_PACK_STAGE", &stage)
                .env("TIDEFS_TEST_AUX_PACK_FAULT", &notice);
        },
    );
    let status = f.job("status", None);
    let original_token = status["instance"].as_str().unwrap();
    fd.write_all_at(&Page([0x11; 4096]).0, 0).unwrap();
    f.snap(&"09".repeat(16), original_token, status["generation"].as_u64().unwrap() + 1);
    fd.write_all_at(&Page([0x33; 4096]).0, 0).unwrap();
    fd.sync_data().unwrap();
    let width = damage_body.then_some(2);
    f.job_with_frames("recycle-one", Some(original_token), width);
    let cut = f.wait("failed")["generation"].as_u64().unwrap();
    assert!(notice.exists() && stage.exists());
    assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 1);
    let held = File::open(&stage).unwrap();
    let intact = fs::read(&stage).unwrap();
    assert_eq!(intact.len(), if damage_body { 12288 } else { 8192 });
    assert!(!tidefs_linux_fsverity::enforced(&held).unwrap());
    File::open(&f.tier).unwrap().sync_all().unwrap();
    drop(fd);
    drop(dev);
    stop_export(original); // Cleanly releases only the carrier and its socket.
    if damage_body {
        // Inject a completed payload mismatch while no owner holds the tier.
        // Keep the entire header, logical length, inode and first frame exact.
        let write = fs::OpenOptions::new().write(true).open(&stage).unwrap();
        write.write_all_at(&[intact[8192] ^ 1], 8192).unwrap();
        write.sync_all().unwrap();
    }
    let stage_bytes = fs::read(&stage).unwrap();
    let stamp = {
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let view = reader.recover_pool(cut).unwrap();
        assert_eq!(view.read_volume(VOL, 0, 4096).unwrap(), [0x33; 4096]);
        assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, 4096).unwrap(), [0x11; 4096]);
        view.stamp()
    };
    let (mut srv, dev, fd) = f.attach(cut, blake3::Hash::from_bytes(stamp.digest).to_hex().as_str());
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    assert_ne!(token, original_token);
    let admitted = status["generation"].as_u64().unwrap();
    assert_eq!(admitted, cut + 1);
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let before = fs::read(&f.member).unwrap();
    f.job_with_frames("recycle-one", Some(token), Some(2));
    let deadline = Instant::now() + Duration::from_secs(8);
    let published = loop {
        let s = f.job("status", None);
        match s["state"].as_str() {
            Some("complete") => break s["generation"].as_u64().unwrap(),
            Some("pending") if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => panic!("the inherited stage hid a usable bank slot: {s}"),
        }
    };
    assert_eq!(published, admitted + 1);
    let one = f.tier.join("tidefs-bank-1.tpack");
    assert!(!f.tier.join("tidefs-bank-0.tpack").exists());
    assert_eq!(fs::metadata(&stage).unwrap().ino(), held.metadata().unwrap().ino());
    assert_eq!(fs::read(&stage).unwrap(), stage_bytes);
    assert!(!tidefs_linux_fsverity::enforced(&held).unwrap());
    let packed = fs::read(&one).unwrap();
    assert_eq!(packed.len(), 12288);
    if damage_body {
        assert_eq!(&packed[..8192], &stage_bytes[..8192]);
        assert_eq!(packed, intact);
        assert_ne!(&packed[8192..], &stage_bytes[8192..]);
    }
    assert!(tidefs_linux_fsverity::enforced(&File::open(&one).unwrap()).unwrap());
    let mut sources = before.chunks_exact(4096).enumerate()
        .filter(|(_, b)| *b == &packed[4096..8192]);
    let source = sources.next().unwrap().0 * 4096;
    assert!(sources.next().is_none());
    let mut page = Page([0; 4096]);
    for value in 1..=96 {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            match fd.write_at(&Page([value; 4096]).0, 16384) {
                Ok(4096) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) && Instant::now() < end => {
                    thread::sleep(Duration::from_millis(10));
                }
                other => panic!("churn: {other:?}"),
            }
        }
        fd.read_exact_at(&mut page.0, 0).unwrap();
        assert_eq!(page.0, [0x33; 4096]);
    }
    assert_eq!(fs::read_to_string(&seq).unwrap(), diskseq);
    let tip = f.job("status", None)["generation"].as_u64().unwrap();
    assert_eq!(tip, published + 96);
    let after = fs::read(&f.member).unwrap();
    assert_eq!(after.len(), before.len());
    assert_ne!(&after[source..source + 4096], &packed[4096..8192]);
    assert_eq!(fs::read(&stage).unwrap(), stage_bytes);
    srv.0.kill().unwrap();
    assert_eq!(srv.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(tip).unwrap();
    let mut expected = [0; 20480];
    expected[..4096].fill(0x33);
    expected[16384..].fill(96);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    expected[..4096].fill(0x11);
    expected[16384..].fill(0);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    eprintln!("inherited stage untouched; source {source} reused on the same live device; cold bytes exact at {tip}");
}

struct SeparateTier(PathBuf);

impl SeparateTier {
    fn mount(f: &Fixture) -> Self {
        assert_ne!(
            fs::read_link("/proc/self/ns/mnt").unwrap(),
            fs::read_link("/proc/1/ns/mnt").unwrap()
        );
        let image = f._dir.path().join("tier.img");
        File::create_new(&image).unwrap().set_len(64 << 20).unwrap();
        assert!(Command::new("mkfs.ext4")
            .args(["-q", "-b", "4096", "-O", "verity"])
            .arg(&image)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("mount")
            .args(["-o", "loop"])
            .arg(&image)
            .arg(&f.tier)
            .status()
            .unwrap()
            .success());
        let tier = Self(f.tier.clone());
        fs::set_permissions(&tier.0, fs::Permissions::from_mode(0o700)).unwrap();
        tier
    }

    fn remount(&self, read_only: bool) -> std::io::Result<()> {
        let target = std::ffi::CString::new(self.0.as_os_str().as_encoded_bytes()).unwrap();
        let flags = libc::MS_REMOUNT | if read_only { libc::MS_RDONLY } else { 0 };
        // This is the root of the fixture's private loop mount, not a bind.
        let rc = unsafe {
            libc::mount(
                std::ptr::null(),
                target.as_ptr(),
                std::ptr::null(),
                flags,
                std::ptr::null(),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

impl Drop for SeparateTier {
    fn drop(&mut self) {
        let status = Command::new("umount").arg(&self.0).status().unwrap();
        if !thread::panicking() {
            assert!(status.success());
        }
    }
}

fn retry_owned_stage(fault: Option<&str>) {
    exercise_stage_retry(fault, false)
}

fn exercise_stage_retry(fault: Option<&str>, remount: bool) {
    let (f, vol) = Fixture::with_slots(192, Some(2));
    let tier = remount.then(|| SeparateTier::mount(&f));
    let stage = f.tier.join(".tidefs-bank-stage-1");
    let notice = f._dir.path().join("stage-sync-eio");
    let (mut srv, dev, fd) = f.attach_with(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
        |cmd| {
            if let Some(mode) = fault {
                cmd.env("LD_PRELOAD", pack_fault_library(f._dir.path()))
                    .env("TIDEFS_TEST_AUX_PACK_DIR", f.tier.canonicalize().unwrap())
                    .env(mode, "1")
                    .env("TIDEFS_TEST_PACK_STAGE", &stage)
                    .env("TIDEFS_TEST_AUX_PACK_FAULT", &notice);
            }
        },
    );
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let st = f.job("status", None);
    let token = st["instance"].as_str().unwrap();
    let recycle = |want| {
        f.job("recycle-one", Some(token));
        f.wait(want)["generation"].as_u64().unwrap()
    };
    let write = |v| fd.write_all_at(&Page([v; 4096]).0, 0).unwrap();
    let zero = f.tier.join("tidefs-bank-0.tpack");
    let one = f.tier.join("tidefs-bank-1.tpack");
    write(0x11);
    let captured = recycle("complete");
    f.snap(&"09".repeat(16), token, captured);
    let pinned = fs::read(&zero).unwrap();
    write(0x22);
    if fault.is_none() {
        fs::write(&one, b"foreign destination").unwrap();
    }
    let cut = recycle("failed");
    assert_eq!(cut, captured + 2);
    if let Some(tier) = &tier {
        assert!(notice.exists() && stage.exists() && !one.exists());
        tier.remount(true).expect("owned stage blocked read-only tier remount");
        assert_eq!(
            File::create_new(f.tier.join("readonly-probe"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        let mut current = Page([0; 4096]);
        fd.read_exact_at(&mut current.0, 0).unwrap();
        assert_eq!(current.0, [0x22; 4096]);
        fd.sync_data().unwrap();
        tier.remount(false).unwrap();
        eprintln!("separate ext4 tier remounted read-only and back on the original device");
    }
    if fault.is_some() {
        assert!(notice.exists() && !one.exists());
        fs::write(&one, b"foreign destination").unwrap();
    }
    let conflict = fs::metadata(&one).unwrap().ino();
    assert_eq!(fs::read(&one).unwrap(), b"foreign destination");
    let stale = File::open(&stage).unwrap();
    assert_eq!(tidefs_linux_fsverity::enforced(&stale).unwrap(),
               fault != Some("TIDEFS_TEST_AUX_PACK_STAGE_ID_FAULT"));
    let mut stale_bytes = [0; 8192];
    stale.read_exact_at(&mut stale_bytes, 0).unwrap();
    write(0x33);
    let prior = fs::read(&f.member).unwrap();
    assert_eq!(recycle("failed"), cut + 1);
    assert_eq!(fs::metadata(&one).unwrap().ino(), conflict);
    assert_eq!(fs::read(&stage).unwrap(), stale_bytes);
    assert_eq!(fs::read(&f.member).unwrap(), prior);
    fs::remove_file(&one).unwrap();

    // The writer's old stage cannot authorize unlink of a substitute.
    let moved = f.tier.join("held-stage");
    fs::rename(&stage, &moved).unwrap();
    fs::write(&stage, &stale_bytes).unwrap();
    let substitute = fs::metadata(&stage).unwrap().ino();
    assert_eq!(recycle("failed"), cut + 1);
    assert_eq!(fs::metadata(&stage).unwrap().ino(), substitute);
    assert_eq!(fs::read(&f.member).unwrap(), prior);
    fs::remove_file(&stage).unwrap();
    fs::rename(&moved, &stage).unwrap();

    f.job("recycle-one", Some(token));
    let end = Instant::now() + Duration::from_secs(8);
    let published = loop {
        let status = f.job("status", None);
        match status["state"].as_str() {
            Some("complete") => break status["generation"].as_u64().unwrap(),
            Some("pending") if Instant::now() < end => thread::sleep(Duration::from_millis(5)),
            _ => panic!("a superseded stage blocked the live writer: {status}"),
        }
    };
    assert_eq!(published, cut + 2);
    assert_eq!(stale.metadata().unwrap().nlink(), 0);
    assert!(!stage.exists());
    assert_ne!(fs::metadata(&one).unwrap().ino(), stale.metadata().unwrap().ino());
    assert_eq!(fs::read(&zero).unwrap(), pinned);
    let replacement = fs::read(&one).unwrap();
    let mut sources = prior.chunks_exact(4096).enumerate().filter(|(_, b)| *b == &replacement[4096..]);
    let source = sources.next().unwrap().0 * 4096;
    assert!(sources.next().is_none());
    assert_eq!(&fs::read(&f.member).unwrap()[source..source + 4096], &replacement[4096..]);
    let mut page = Page([0; 4096]);
    for i in 1..=96 {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            match fd.write_at(&Page([i; 4096]).0, 16384) {
                Ok(4096) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) && Instant::now() < end => {
                    thread::sleep(Duration::from_millis(10));
                }
                other => panic!("churn: {other:?}"),
            }
        }
        fd.read_exact_at(&mut page.0, 0).unwrap();
        assert_eq!(page.0, [0x33; 4096]);
    }
    assert_eq!(fs::read_to_string(&seq).unwrap(), diskseq);
    let tip = f.job("status", None)["generation"].as_u64().unwrap();
    assert_eq!(tip, published + 96);
    let after = fs::read(&f.member).unwrap();
    assert_eq!(after.len(), prior.len());
    assert_ne!(&after[source..source + 4096], &replacement[4096..]);
    srv.0.kill().unwrap();
    assert_eq!(srv.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(tip).unwrap();
    let mut expected = [0; 20480];
    expected[..4096].fill(0x33);
    expected[16384..].fill(96);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    expected[..4096].fill(0x11);
    expected[16384..].fill(0);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    eprintln!("stage retry: fault={fault:?} source {source} overwritten, original diskseq retained, cold live and snapshot exact at {tip}");
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity and project quotas"]
fn coalesced_pack_releases_capacity_on_the_original_device() {
    coalesce_at_quota(false, false);
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity and project quotas"]
fn coalesce_retries_the_exact_renamed_destination() {
    coalesce_at_quota(true, false);
}

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity and project quotas"]
fn retire_only_funds_the_next_pack_allocation() {
    coalesce_at_quota(false, true);
}

fn coalesce_at_quota(fault: bool, retire_only: bool) {
    let quota_tool = std::env::var_os("TIDEFS_TEST_QUOTA_TOOL").unwrap();
    let quota_device = std::env::var_os("TIDEFS_TEST_QUOTA_DEVICE").unwrap();
    let (f, volume) = Fixture::with_slots(128, Some(3));
    assert!(Command::new("chattr").args(["-p", "93", "+P"]).arg(&f.tier)
        .status().unwrap().success());
    let quota = |kib: Option<String>| -> (u64, u64) {
        let out = Command::new(&quota_tool).arg(&quota_device).arg("93")
            .args(kib).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let stdout = std::str::from_utf8(&out.stdout).unwrap();
        let mut fields = stdout.split_whitespace().map(|n| n.parse().unwrap());
        (fields.next().unwrap(), fields.next().unwrap())
    };
    let names = [0, 1, 2].map(|i| f.tier.join(format!("tidefs-bank-{i}.tpack")));
    let notice = f._dir.path().join("coalesce-sync-failed");
    let (mut owner, dev, fd) = f.attach_with(
        volume["generation"].as_u64().unwrap(),
        volume["root_digest"].as_str().unwrap(),
        |cmd| {
            if fault {
                cmd.env("LD_PRELOAD", pack_fault_library(f._dir.path()))
                    .env("TIDEFS_TEST_AUX_PACK_DIR", f.tier.canonicalize().unwrap())
                    .env("TIDEFS_TEST_AUX_PACK_FAULT", &notice)
                    .env("TIDEFS_TEST_PACK_RENAMED", &names[2]);
            }
        },
    );
    let caps = fs::read_to_string(format!("/proc/{}/status", owner.0.id())).unwrap();
    let effective = u64::from_str_radix(
        caps.lines().find_map(|s| s.strip_prefix("CapEff:\t")).unwrap(), 16,
    ).unwrap();
    assert_eq!(effective & (1 << 24), 0);
    let rdev = fd.metadata().unwrap().rdev();
    let seq = format!("/sys/dev/block/{}:{}/diskseq", libc::major(rdev), libc::minor(rdev));
    let diskseq = fs::read_to_string(&seq).unwrap();
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    let write = |offset, byte| fd.write_all_at(&Page([byte; 4096]).0, offset).unwrap();
    let move_one = |want| {
        f.job("recycle-one", Some(token));
        f.wait(want)["generation"].as_u64().unwrap()
    };
    write(4096, 0x11);
    f.snap(&"09".repeat(16), token, f.job("status", None)["generation"].as_u64().unwrap());
    write(0, 0x22);
    move_one("complete");
    write(8192, 0x33);
    let before = move_one("complete");
    let old = [File::open(&names[0]).unwrap(), File::open(&names[1]).unwrap()];
    let bytes = [fs::read(&names[0]).unwrap(), fs::read(&names[1]).unwrap()];
    assert!(!names[2].exists());
    let merge = || f.job_with_frames("coalesce", Some(token), Some(2));
    let mut renamed = None;
    if fault {
        let member = fs::read(&f.member).unwrap();
        merge();
        assert_eq!(f.wait("failed")["generation"], before);
        assert!(notice.exists());
        let name = &names[2];
        let parked = f.tier.join("parked-pack");
        let held = File::open(name).unwrap();
        assert!(tidefs_linux_fsverity::enforced(&held).unwrap());
        fs::rename(name, &parked).unwrap();
        // An empty substitute needs no charged data block, so this control
        // is not sensitive to a quota ID left from the previous test.
        let substitute = File::create_new(name).unwrap();
        let foreign = substitute.metadata().unwrap().ino();
        assert_ne!(foreign, held.metadata().unwrap().ino());
        merge();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let status = f.job("status", None);
            match status["state"].as_str() {
                Some("failed" | "blocked") => {
                    assert_eq!(status["generation"], before);
                    break;
                }
                Some("pending" | "running") if Instant::now() < deadline =>
                    thread::sleep(Duration::from_millis(5)),
                _ => panic!("a substituted name must not authorize selection: {status}"),
            }
        }
        let current = fs::metadata(name).unwrap();
        assert_eq!(current.ino(), foreign);
        assert_eq!(current.len(), 0);
        assert_eq!(fs::read(&f.member).unwrap(), member);
        assert_eq!(fs::metadata(&parked).unwrap().ino(), held.metadata().unwrap().ino());
        fs::rename(&parked, name).unwrap();
        assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 3);
        renamed = Some(held);
    }
    merge();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let status = f.job("status", None);
        match status["state"].as_str() {
            Some("complete") => {
                assert_eq!(status["generation"], before + 1);
                break;
            }
            Some("pending" | "running") if Instant::now() < deadline =>
                thread::sleep(Duration::from_millis(5)),
            _ => panic!("exact coalesce destination was not selected: {status}"),
        }
    }
    if let Some(held) = renamed {
        assert_eq!(held.metadata().unwrap().ino(), fs::metadata(&names[2]).unwrap().ino());
        eprintln!("failed coalesce retried at generation {before} with all three slots occupied");
    }
    let group = fs::read(&names[2]).unwrap();
    assert_eq!(group.len(), 3 * 4096);
    assert_eq!(&group[4096..8192], &bytes[0][4096..]);
    assert_eq!(&group[8192..], &bytes[1][4096..]);
    // The prior descriptor still owns both old packs until a later root.
    assert_eq!(old[0].metadata().unwrap().nlink(), 1);
    assert_eq!(old[1].metadata().unwrap().nlink(), 1);
    let charged = quota(None).1;
    assert_eq!(charged % 1024, 0);
    let limit = charged / 1024;
    assert_eq!(quota(Some(limit.to_string())), (limit, charged));
    let retire = |want| {
        f.job("retire-one", Some(token));
        f.wait(want)["generation"].as_u64().unwrap()
    };
    if retire_only {
        // Both old packs belong to the still-retained predecessor.
        assert_eq!(retire("blocked"), before + 1);
        assert_eq!(quota(None), (limit, charged));
        assert!(names.iter().all(|n| n.exists()));
        // A snapshot rotates the predecessor without creating a member data row.
        f.snap(&"0a".repeat(16), token, before + 1);
        let member = fs::read(&f.member).unwrap();
        assert_eq!(retire("complete"), before + 2);
        assert_eq!(fs::read(&f.member).unwrap(), member);
        assert_eq!(old.iter().filter(|f| f.metadata().unwrap().nlink() == 0).count(), 1);
    }
    write(16384, 0x44);
    fd.sync_all().unwrap();
    let cut = before + 2 + u64::from(retire_only);
    let member_before = fs::read(&f.member).unwrap();
    // Compact can allocate in a vacancy but cannot retire another pack.
    let allocate = |want| {
        if retire_only {
            f.job("compact-one", Some(token));
            f.wait(want)["generation"].as_u64().unwrap()
        } else {
            move_one(want)
        }
    };
    assert_eq!(allocate("failed"), cut);
    let unlinked = old.iter().position(|f| f.metadata().unwrap().nlink() == 0).unwrap();
    let mut same = vec![0; bytes[unlinked].len()];
    old[unlinked].read_exact_at(&mut same, 0).unwrap();
    assert_eq!(same, bytes[unlinked]);
    assert_eq!(quota(None), (limit, charged));
    assert_eq!(fs::read(&f.member).unwrap(), member_before);
    drop(old);
    let released = quota(None).1;
    assert!(released < charged);
    let tip = allocate("complete");
    assert_eq!(tip, cut + 1);
    let new_pack = fs::read(&names[unlinked]).unwrap();
    assert_ne!(new_pack, bytes[unlinked]);
    assert_eq!(fs::read(&names[2]).unwrap(), group);
    assert_eq!(fs::read_to_string(seq).unwrap(), diskseq);
    assert_eq!(f.job("status", None)["instance"], token);
    let mut expected = vec![0; 20480];
    for (offset, byte) in [(0, 0x22), (4096, 0x11), (8192, 0x33), (16384, 0x44)] {
        expected[offset..offset+4096].fill(byte);
    }
    let mut live = Page([0; 4096]);
    for (q, expected) in expected.chunks_exact(4096).enumerate() {
        fd.read_exact_at(&mut live.0, q as u64 * 4096).unwrap();
        assert_eq!(live.0, expected);
    }
    fd.sync_all().unwrap();
    owner.0.kill().unwrap();
    assert_eq!(owner.0.wait().unwrap().signal(), Some(9));
    drop(fd);
    drop(dev);
    let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let view = reader.recover_pool(tip).unwrap();
    assert_eq!(view.stamp().generation.get(), tip);
    assert_eq!(view.read_volume(VOL, 0, expected.len()).unwrap(), expected);
    expected.fill(0);
    expected[4096..8192].fill(0x11);
    assert_eq!(view.read_volume_snapshot(VOL, [9; 16], 0, expected.len()).unwrap(), expected);
    if retire_only {
        expected[..4096].fill(0x22);
        expected[8192..12288].fill(0x33);
        assert_eq!(view.read_volume_snapshot(VOL, [10; 16], 0, expected.len()).unwrap(), expected);
        eprintln!("retired one inode without a map edit while retaining both snapshots");
    }
    eprintln!("same diskseq {diskseq:?}: {limit} KiB, charged {charged}, after close {released}; exact coalesced cold tip {tip}");
}
