// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    sync::mpsc,
};
use tidefs_canonical_frame::FRAME_BYTES as B;
use tidefs_local_member::{MemberReader, RootCopy};

#[repr(align(4096))]
struct Page([u8; B]);
fn direct(dev: &File) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap()
}
fn read_page(fd: &File, offset: u64, byte: u8) {
    let mut out = Page([0; B]);
    fd.read_exact_at(&mut out.0, offset).unwrap();
    assert_eq!(out.0, [byte; B]);
}

fn wait_for_size_cut(owner: &mut Server) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = owner.0.try_wait().unwrap() {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "exporter did not hit backup descriptor cut"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.signal(), Some(libc::SIGXFSZ));
}

fn interrupt_write(mut owner: Server, fd: File, limit: u64) {
    let rc = Command::new("prlimit")
        .args([
            "--pid",
            &owner.0.id().to_string(),
            &format!("--fsize={limit}:{limit}"),
        ])
        .status()
        .unwrap();
    assert!(rc.success());
    // Linux signals the owner at the selected backup descriptor boundary.
    let (tx, rx) = mpsc::channel();
    let io = thread::spawn(move || {
        let _ = tx.send(fd.write_at(&Page([0x77; B]).0, 0));
    });
    wait_for_size_cut(&mut owner);
    assert!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap().is_err(),
        "torn write was acknowledged"
    );
    io.join().unwrap();
}

fn assert_no_inherited_grant(socket: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["block", "reclaim", "status", "--json", "--socket"])
        .arg(socket)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["available_frames"], 0);
    assert_eq!(report["slots_examined"], 0);
    assert_eq!(report["state"], "idle");
}

#[test]
#[ignore = "requires isolated Linux ublk, prlimit and local TMPDIR"]
fn torn_publication_after_live_slot_reuse_recovers_only_the_flushed_write() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = t.path().join("member");
    let arena = LABEL_AREA_BYTES as usize;
    let end = arena + 46 * B;
    let size = end + arena;
    let mut p = LocalPool::create_reclaimable(&path, ID, size as u64).unwrap();
    p.create_volume(VOL, 3 * B as u64).unwrap();
    p.write_volume(VOL, 2 * B as u64, &[0x5a; B]).unwrap();
    for i in 1..=7 {
        p.write_volume(VOL, 0, &[i; B]).unwrap();
    }
    let view = p.view().unwrap();
    assert_eq!(view.remaining_append_bytes(), 0);
    let floor = view.stamp().generation.get();
    let mut key = view
        .volume_projection(VOL)
        .unwrap()
        .chunk(0)
        .unwrap()
        .unwrap()
        .reference()
        .key;
    drop(p);
    let socket = t.path().join("job.sock");
    let mut cmd = export_command(&path, VOL, floor, None);
    cmd.arg("--job-socket").arg(&socket);
    let (owner, dev, sys) = ublk::wait_for_export(Server(cmd.spawn().unwrap()));
    assert_no_inherited_grant(&socket);
    let fd = direct(&dev);
    drop(dev);
    // No append space or pre-existing grant. Only a fresh verified mark
    // under this writer's lock may supply the first request.
    let page = Page([0x33; B]);
    read_page(&fd, 0, 7);
    assert_eq!(fd.write_at(&page.0, 0).unwrap(), B);
    let prev = flushes(&sys);
    fd.sync_all().unwrap();
    assert!(flushes(&sys) > prev);
    read_page(&fd, 0, 0x33);
    read_page(&fd, 2 * B as u64, 0x5a);
    // Quiescent, read-only observation, not a restored image or another pool
    // owner. Backup is written before primary on the next parity.
    let before = fs::read(&path).unwrap();
    assert_eq!(before.len(), size);
    let g = floor + 2; // takeover and acknowledged replacement
    let slot = |generation: u64| (1 + generation as usize % 2) * B;
    let tip = &before[slot(g)..slot(g) + B];
    assert_eq!(&tip[..8], b"TIDEROOT");
    assert_eq!(&tip[56..64], &g.to_le_bytes());
    assert_eq!(tip, &before[end + slot(g)..end + slot(g) + B]);
    let digest = *blake3::hash(&tip[..B - 32]).as_bytes();
    assert_eq!(&tip[B - 32..], &digest);
    let backup = end + slot(g + 1);
    const PART: usize = 88; // midway through parent digest
    let limit = backup + PART;
    interrupt_write(owner, fd, limit as u64);
    let after = fs::read(&path).unwrap();
    assert_eq!(after.len(), size);
    assert_eq!(&after[..arena], &before[..arena]);
    let spent = before[arena..end]
        .chunks_exact(B)
        .zip(after[arena..end].chunks_exact(B))
        .filter(|(old, new)| old != new && old.iter().any(|b| *b != 0))
        .count();
    assert!(
        spent > 0,
        "fault did not follow real overwrites of occupied prefix slots"
    );
    // Compare the entire first data frame of the failed request against an
    // independent encoding. Do not count unrelated metadata churn as data reuse.
    key.version = g + 1;
    let mut failed_frame = [0; B];
    tidefs_canonical_frame::encode_into(
        key,
        &[0x77; tidefs_canonical_frame::MAX_PAYLOAD],
        &mut failed_frame,
    )
    .unwrap();
    assert!(before[arena..end]
        .chunks_exact(B)
        .zip(after[arena..end].chunks_exact(B))
        .any(|(old, new)| old != new && old.iter().any(|b| *b != 0) && new == failed_frame));
    let mut expected = before[end..].to_vec();
    let offset = slot(g + 1);
    let mut prefix = tip[..PART].to_vec();
    prefix[56..64].copy_from_slice(&(g + 1).to_le_bytes());
    prefix[64..72].copy_from_slice(&g.to_le_bytes());
    prefix[72..PART].copy_from_slice(&digest[..PART - 72]);
    expected[offset..offset + PART].copy_from_slice(&prefix);
    assert_eq!(
        &after[end..],
        expected.as_slice(),
        "not the intended backup cut"
    );
    let r = MemberReader::open(&path, ID).unwrap();
    let view = r.recover_pool(g).unwrap();
    assert_eq!(view.stamp().generation.get(), g);
    assert_eq!(view.stamp().digest, digest);
    assert_eq!(view.remaining_append_bytes(), 0);
    assert_eq!(
        view.root_pairs()[((g + 1) % 2) as usize].backup,
        RootCopy::Damaged
    );
    assert_eq!(view.read_volume(VOL, 0, B).unwrap(), [0x33; B]);
    assert_eq!(view.read_volume(VOL, 2 * B as u64, B).unwrap(), [0x5a; B]);
    drop(r);
    assert!(
        fs::read(&path).unwrap() == after,
        "read-only recovery changed the member"
    );
    let socket = t.path().join("next-job.sock");
    let mut cmd = export_command(&path, VOL, g, None);
    cmd.args([
        "--expected-root-digest",
        blake3::Hash::from_bytes(digest).to_hex().as_str(),
    ])
    .arg("--job-socket")
    .arg(&socket);
    let (owner, dev, _) = ublk::wait_for_export(Server(cmd.spawn().unwrap()));
    let fd = direct(&dev);
    read_page(&fd, 0, 0x33);
    read_page(&fd, 2 * B as u64, 0x5a);
    assert_no_inherited_grant(&socket);
    let replacement = Page([0x44; B]);
    assert_eq!(fd.write_at(&replacement.0, 0).unwrap(), B);
    fd.sync_all().unwrap();
    drop(fd);
    drop(dev);
    stop_export(owner);
    let reader = MemberReader::open(&path, ID).unwrap();
    let next = reader.recover_pool(g + 2).unwrap();
    assert_eq!(
        next.stamp().generation.get(),
        g + 2,
        "one takeover and one fresh-owner write"
    );
    assert_eq!(next.read_volume(VOL, 0, B).unwrap(), replacement.0);
    assert_eq!(next.read_volume(VOL, 2 * B as u64, B).unwrap(), [0x5a; B]);
    eprintln!("{spent} occupied slots overwritten before SIGXFSZ; recovered acknowledged generation {g}, root {}, replacement committed only after a fresh scan",blake3::Hash::from_bytes(digest));
}

#[test]
#[ignore = "requires isolated Linux ublk, prlimit and local TMPDIR"]
fn reclaimable_takeover_after_last_append_was_not_published() {
    last_append_cut(true);
}

#[test]
#[ignore = "requires isolated Linux ublk, prlimit and local TMPDIR"]
fn append_only_takeover_refuses_an_abandoned_final_slot() {
    last_append_cut(false);
}

fn last_append_cut(reclaimable: bool) {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let end = LABEL_AREA_BYTES + 51 * B as u64;
    let size = end + LABEL_AREA_BYTES;
    let mut pool = if reclaimable {
        LocalPool::create_reclaimable(&path, ID, size)
    } else {
        LocalPool::create_new(&path, ID, size)
    }
    .unwrap();
    pool.create_volume(VOL, 3 * B as u64).unwrap();
    pool.write_volume(VOL, 2 * B as u64, &[0x5a; B]).unwrap();
    for value in 1..=7 {
        pool.write_volume(VOL, 0, &[value; B]).unwrap();
    }
    let view = pool.view().unwrap();
    assert_eq!(view.remaining_append_bytes(), 5 * B as u64);
    let floor = view.stamp().generation.get();
    drop(pool);
    let (owner, dev, _) = attach(&path, floor);
    let fd = direct(&dev);
    drop(dev);
    fd.sync_all().unwrap();
    read_page(&fd, 0, 7);
    let before = fs::read(&path).unwrap();
    // All five staging frames fit, but the first backup-root byte does not.
    interrupt_write(owner, fd, end);
    let after = fs::read(&path).unwrap();
    let tail = end as usize - 5 * B..end as usize;
    assert_eq!(&after[..tail.start], &before[..tail.start]);
    assert_eq!(&after[tail.end..], &before[tail.end..]);
    assert!(before[tail.clone()].iter().all(|&b| b == 0));
    assert!(after[tail.clone()]
        .chunks_exact(B)
        .all(|frame| frame.iter().any(|&b| b != 0)));
    let r = MemberReader::open(&path, ID).unwrap();
    let v = r.recover_pool(floor + 1).unwrap();
    let stamp = v.stamp();
    assert_eq!(stamp.generation.get(), floor + 1);
    assert_eq!(v.read_volume(VOL, 0, B).unwrap(), [7; B]);
    assert_eq!(v.read_volume(VOL, 2 * B as u64, B).unwrap(), [0x5a; B]);
    drop(r);
    let mut cmd = export_command(&path, VOL, floor + 1, None);
    cmd.args([
        "--expected-root-digest",
        &blake3::Hash::from_bytes(stamp.digest).to_hex(),
    ]);
    if !reclaimable {
        expect_refused(cmd, "no space left on device");
        assert_eq!(fs::read(&path).unwrap(), after);
        return;
    }
    // Interrupt recovery itself after its allocator has persisted, before
    // either new descriptor is written. A later owner must still recover.
    let mut cut = Server(
        export_command(&path, VOL, floor + 1, Some(end))
            .spawn()
            .unwrap(),
    );
    wait_for_size_cut(&mut cut);
    drop(cut);
    let interrupted = fs::read(&path).unwrap();
    let prefix = LABEL_AREA_BYTES as usize..tail.start;
    assert_eq!(interrupted[..prefix.start], after[..prefix.start]);
    assert_eq!(interrupted[prefix.end..], after[prefix.end..]);
    assert_eq!(
        interrupted[prefix.clone()]
            .chunks_exact(B)
            .zip(after[prefix].chunks_exact(B))
            .filter(|(new, old)| new != old)
            .count(),
        1
    );
    let (owner, dev, _) = ublk::wait_for_export(Server(cmd.spawn().unwrap()));
    let fd = direct(&dev);
    read_page(&fd, 0, 7);
    read_page(&fd, 2 * B as u64, 0x5a);
    // Recovery may use an unreachable old slot for its allocator, never bytes
    // from the unpublished suffix or a frame belonging to either retained root.
    let recovered = fs::read(&path).unwrap();
    assert_eq!(recovered[tail.clone()], after[tail]);
    assert_eq!(fd.write_at(&Page([0x44; B]).0, 0).unwrap(), B);
    fd.sync_all().unwrap();
    drop(fd);
    drop(dev);
    stop_export(owner);
    let r = MemberReader::open(&path, ID).unwrap();
    let v = r.recover_pool(floor + 3).unwrap();
    assert_eq!(v.stamp().generation.get(), floor + 3);
    assert_eq!(v.remaining_append_bytes(), 0);
    assert_eq!(v.read_volume(VOL, 0, B).unwrap(), [0x44; B]);
    assert_eq!(v.read_volume(VOL, 2 * B as u64, B).unwrap(), [0x5a; B]);
}

#[test]
#[ignore = "requires isolated Linux ublk and local TMPDIR"]
fn reclaimable_takeover_cannot_spend_a_slot_still_referenced_by_either_root() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let end = LABEL_AREA_BYTES + 16 * B as u64;
    let mut pool = LocalPool::create_reclaimable(&path, ID, end + LABEL_AREA_BYTES).unwrap();
    let stamp = pool.create_volume(VOL, 3 * B as u64).unwrap();
    // Only the genesis and initial dataset roots exist. Every committed slot
    // is reachable from at least one of them. Reconstruct the abandoned tail.
    drop(pool);
    let f = OpenOptions::new().write(true).open(&path).unwrap();
    f.write_all_at(&[0x87; B], end - B as u64).unwrap();
    f.sync_all().unwrap();
    drop(f);
    let before = fs::read(&path).unwrap();
    expect_refused(
        export_command(&path, VOL, stamp.generation.get(), None),
        "no space left on device",
    );
    assert!(fs::read(&path).unwrap() == before);
}
