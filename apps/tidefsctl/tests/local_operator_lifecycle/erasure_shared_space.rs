// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{attach, content, ctl, json, success, Pool, MIB};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{
        fs::{FileExt, OpenOptionsExt},
        process::ExitStatusExt,
    },
    path::Path,
    process::Command,
};

const BLOCK: usize = 4096;
const GRAIN: usize = 128 << 10;
const TAIL: usize = 2 * GRAIN;
const FILES: usize = 12;
const VOLUME: usize = 192 * MIB;

fn available(path: &Path) -> u64 {
    let stat = rustix::fs::statvfs(path).unwrap();
    stat.f_bavail * stat.f_frsize
}

// Model: PoolPayloadAdmission.either_barrier_order only applies when the
// physical append really fits its claim. Exercise that premise through FUSE
// and ublk, including an untouched old tail that grows to a full file chunk.
#[test]
#[ignore = "requires isolated Linux FUSE and ublk, built with tidefs-local-object-store/distributed-repair"]
fn sparse_files_and_volume_recover_at_the_erasure_pool_limit() {
    let work = tempfile::tempdir().unwrap().keep();
    for (name, volume_first) in [("volume-first", true), ("files-first", false)] {
        let mut pool = Pool::new(&work, name);
        let peers = [1, 2, 3].map(|i| work.join(format!("{name}-{i}.img")));
        for path in std::iter::once(&pool.member).chain(&peers) {
            File::create(path)
                .unwrap()
                .set_len(48 * MIB as u64)
                .unwrap();
        }
        let extra = peers.each_ref().map(|p| p.as_path());
        json(
            pool.create()
                .args(extra)
                .args(["--no-mount", "--redundancy", "erasure=3+1"]),
        );
        json(
            ctl()
                .args([
                    "volume",
                    "create",
                    &format!("{}/a", pool.name),
                    "--size",
                    &VOLUME.to_string(),
                    "--devices",
                ])
                .arg(&pool.member)
                .args(extra),
        );
        pool.mount_again_on(&[], &extra);
        let (client, vol) = attach(&pool, "a", 0);
        let paths: Vec<_> = (0..FILES)
            .map(|i| pool.mount.join(format!("tail-{i}")))
            .collect();
        let mut alloc = vec![0; MIB + BLOCK - 1];
        let lo = alloc.as_ptr().align_offset(BLOCK);
        let buf = &mut alloc[lo..lo + MIB];
        let files: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let fd = OpenOptions::new()
                    .create_new(true)
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_DIRECT)
                    .open(path)
                    .unwrap();
                content(1, i, &mut buf[..BLOCK]);
                fd.write_all_at(&buf[..BLOCK], 0).unwrap();
                fd
            })
            .collect();
        for fd in &files {
            fd.sync_all().unwrap();
        }
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        let before = available(&pool.mount);
        for (i, fd) in files.iter().enumerate() {
            content(2, i, &mut buf[..BLOCK]);
            fd.write_all_at(&buf[..BLOCK], TAIL as u64).unwrap();
        }
        assert!(
            available(&pool.mount) + (FILES * (GRAIN + BLOCK)) as u64 <= before,
            "sparse writes must cover the old partial chunks as well as the new tails"
        );
        let mut accepted = 0;
        for i in 0..VOLUME / MIB {
            content(3, i, buf);
            match vol.write_at(buf, (i * MIB) as u64) {
                Ok(n) => {
                    assert_eq!(n, MIB, "unexpected short aligned write");
                    accepted += n;
                }
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => break,
                Err(e) => panic!("{name}: volume write failed at {accepted}: {e}"),
            }
        }
        assert!(accepted > 0 && accepted < VOLUME);
        vol.read_exact_at(buf, accepted as u64).unwrap();
        assert!(buf.iter().all(|&b| b == 0), "refused MiB changed");
        // A whole request can leave nearly a MiB unused. Fill that gap with
        // separate 4 KiB admissions before either dataset publishes.
        let whole = accepted;
        while accepted < VOLUME {
            let within = accepted % MIB;
            if within == 0 {
                content(3, accepted / MIB, buf);
            }
            match vol.write_at(&buf[within..within + BLOCK], accepted as u64) {
                Ok(n) => {
                    assert_eq!(n, BLOCK);
                    accepted += n;
                }
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => break,
                Err(e) => panic!("{name}: 4 KiB write at {accepted}: {e}"),
            }
        }
        assert!(
            accepted > whole && accepted < VOLUME,
            "fixture did not reach the sub-MiB boundary"
        );
        eprintln!(
            "{name}: admitted {whole} whole-request bytes, {} smaller-request bytes",
            accepted - whole
        );
        vol.read_exact_at(&mut buf[..BLOCK], accepted as u64)
            .unwrap();
        assert!(
            buf[..BLOCK].iter().all(|&b| b == 0),
            "refused block changed"
        );
        if volume_first {
            vol.sync_all().unwrap();
        }
        for fd in &files {
            fd.sync_all().unwrap();
        }
        if !volume_first {
            vol.sync_all().unwrap();
        }
        let mut owner = pool.child.take().unwrap();
        owner.kill().unwrap();
        assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
        drop((files, vol, client));
        success(Command::new("umount").arg(&pool.mount).output().unwrap());
        pool.mount_again_on(&[], &extra);
        let (client, vol) = attach(&pool, "a", 0);
        let mut expected = vec![0; TAIL + BLOCK];
        for (i, path) in paths.iter().enumerate() {
            content(1, i, &mut expected[..BLOCK]);
            content(2, i, &mut expected[TAIL..]);
            assert!(
                fs::read(path).unwrap() == expected,
                "{name}: prefix, hole or tail of file {i}"
            );
        }
        expected.resize(MIB, 0);
        for pos in (0..accepted).step_by(MIB) {
            let n = MIB.min(accepted - pos);
            content(3, pos / MIB, &mut expected);
            expected[n..].fill(0);
            vol.read_exact_at(buf, pos as u64).unwrap();
            assert!(buf == expected, "{name}: volume data diverged at {pos}");
        }
        for guard in [accepted, VOLUME - BLOCK] {
            vol.read_exact_at(&mut buf[..BLOCK], guard as u64).unwrap();
            assert!(
                buf[..BLOCK].iter().all(|&b| b == 0),
                "{name}: guard at {guard}"
            );
        }
        drop(vol);
        pool.export();
        drop(client);
    }
    fs::remove_dir_all(work).unwrap();
}
