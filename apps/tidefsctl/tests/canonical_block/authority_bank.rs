// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::os::unix::fs::MetadataExt;

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn snapshot_pins_first_slot_while_second_recycles_on_one_direct_fd() {
    exercise(false)
}
#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn snapshot_only_page_pins_entire_group_while_other_pack_turns_over() {
    exercise(true)
}
fn exercise(grouped: bool) {
    let (f, vol) = Fixture::with_slots(192, Some(2));
    let (mut srv, dev, fd) = f.attach(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
    );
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
        assert_eq!(job("blocked"), g + 1);
        assert_eq!(
            held.metadata().unwrap().ino(),
            fs::metadata(&one).unwrap().ino()
        );
        write(0x60 + i);
        assert_eq!(job("complete"), g + 3);
        g += 3;
        assert_eq!(held.metadata().unwrap().nlink(), 0);
        assert_ne!(
            held.metadata().unwrap().ino(),
            fs::metadata(&one).unwrap().ino()
        );
        assert_eq!(fs::metadata(&zero).unwrap().ino(), inode);
        assert_eq!(fs::read(&zero).unwrap(), first);
        assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 2);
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
