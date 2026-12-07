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
    let (mut owner, dev, sys) = ublk::wait_for_export(Server(cmd.spawn().unwrap()));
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
    let rc = Command::new("prlimit")
        .args([
            "--pid",
            &owner.0.id().to_string(),
            &format!("--fsize={limit}:{limit}"),
        ])
        .status()
        .unwrap();
    assert!(rc.success());
    // Every arena write fits. Only the backup descriptor pwrite tears. Linux
    // signals the exporter when write_all_at attempts the remainder. No test
    // hook in the publisher, and no racy externally timed kill.
    let (tx, rx) = mpsc::channel();
    let io = thread::spawn(move || {
        let _ = tx.send(fd.write_at(&Page([0x77; B]).0, 0));
    });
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
    assert!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap().is_err(),
        "torn write was acknowledged"
    );
    io.join().unwrap();
    drop(owner);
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
