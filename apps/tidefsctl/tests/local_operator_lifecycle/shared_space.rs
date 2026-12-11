// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{ctl, json, success, Pool};
use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::AsFd,
        unix::{
            fs::{FileExt, FileTypeExt, OpenOptionsExt},
            process::ExitStatusExt,
        },
    },
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tidefs_block_volume_adapter_ublk_control_runtime::issue_get_dev_info2;

const MIB: usize = 1 << 20;
const WANTED: usize = 56;

struct AttachClient(Child);
impl Drop for AttachClient {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

// Attach serially. Only use the name observed at this attachment's position
// in our own mount log. Check the kernel's owner again after opening the fd;
// other guests' or tests' disks are never selected by size or by index alone.
fn attach(pool: &Pool<'_>, name: &str, ordinal: usize) -> (AttachClient, File) {
    let pid = pool.child.as_ref().unwrap().id();
    let mut client = AttachClient(
        ctl()
            .args(["block", "attach", &format!("{}/{}", pool.name, name)])
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let control = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ublk-control")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            client.0.try_wait().unwrap().is_none(),
            "{name} attach exited"
        );
        let log = fs::read_to_string(pool.temp.join("remount.log")).unwrap();
        if let Some(raw) = log
            .lines()
            .filter_map(|line| line.strip_prefix("tidefs ublk carrier: serving /dev/ublkb"))
            .nth(ordinal)
        {
            let id: u32 = raw.parse().unwrap();
            if let Ok(fd) = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_DIRECT | libc::O_NOFOLLOW)
                .open(format!("/dev/ublkb{id}"))
            {
                let info = issue_get_dev_info2(control.as_fd(), id).unwrap();
                assert_eq!((info.dev_id, info.ublksrv_pid), (id, pid as i32));
                let stat = fd.metadata().unwrap();
                assert!(stat.file_type().is_block_device());
                use std::os::unix::fs::MetadataExt;
                let pair = fs::read_to_string(format!("/sys/class/block/ublkb{id}/dev")).unwrap();
                assert_eq!(
                    pair.trim(),
                    format!("{}:{}", libc::major(stat.rdev()), libc::minor(stat.rdev()))
                );
                return (client, fd);
            }
        }
        assert!(Instant::now() < deadline, "{name}: {log}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn content(tag: usize, block: usize, buf: &mut [u8]) {
    let mut hash = blake3::Hasher::new();
    hash.update(&[tag as u8, block as u8]);
    hash.finalize_xof().fill(buf);
}

#[test]
#[ignore = "requires an isolated Linux guest with writable FUSE, ublk, and Pool runtime directories"]
fn two_volumes_share_last_space_across_owner_loss() {
    exercise_shared_space(false);
}

#[test]
#[ignore = "requires an isolated Linux guest with writable FUSE, ublk, and Pool runtime directories"]
fn regular_file_and_volume_share_last_space_across_owner_loss() {
    exercise_shared_space(true);
}

fn endpoints(pool: &Pool<'_>, mixed: bool) -> [(Option<AttachClient>, File); 2] {
    let (a, fd) = attach(pool, "a", 0);
    let other = if mixed {
        (
            None,
            OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_DIRECT)
                .open(pool.mount.join("active"))
                .unwrap(),
        )
    } else {
        let (b, fd) = attach(pool, "b", 1);
        (Some(b), fd)
    };
    [(Some(a), fd), other]
}

fn exercise_shared_space(mixed: bool) {
    let work = tempfile::tempdir().unwrap().keep();
    for (suffix, order) in [("forward", [0, 1]), ("reverse", [1, 0])] {
        let mut pool = Pool::new(&work, suffix);
        OpenOptions::new()
            .write(true)
            .open(&pool.member)
            .unwrap()
            .set_len(96 * MIB as u64)
            .unwrap();
        json(pool.create().arg("--no-mount"));
        for &name in if mixed { &["a"][..] } else { &["a", "b"][..] } {
            json(
                ctl()
                    .args([
                        "volume",
                        "create",
                        &format!("{}/{}", pool.name, name),
                        "--size",
                        "100663296",
                        "--devices",
                    ])
                    .arg(&pool.member),
            );
        }
        pool.mount_again(&[]);
        let marker = pool.mount.join("control");
        fs::write(&marker, b"independently committed file").unwrap();
        File::open(&marker).unwrap().sync_all().unwrap();
        if mixed {
            // Sparse size is durable before payloads: this checks physical
            // COW demand rather than logical file growth or a quota failure.
            let file = File::create(pool.mount.join("active")).unwrap();
            file.set_len(64 * MIB as u64).unwrap();
            file.sync_all().unwrap();
        }
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        let disks = endpoints(&pool, mixed);
        let mut alloc = vec![0u8; MIB + 4095];
        let aligned = alloc.as_ptr().align_offset(4096);
        let buf = &mut alloc[aligned..aligned + MIB];
        let mut count = [0; 2];
        let writers = if mixed { [order[1], order[0]] } else { [0, 1] };
        for tag in writers {
            let fd = &disks[tag].1;
            for i in 0..WANTED {
                content(tag, i, buf);
                match fd.write_at(buf, (i * MIB) as u64) {
                    Ok(n) => {
                        assert_eq!(n, MIB);
                        count[tag] += 1;
                    }
                    Err(e) => {
                        assert_eq!(e.raw_os_error(), Some(libc::ENOSPC));
                        fd.read_exact_at(buf, (i * MIB) as u64).unwrap();
                        assert!(buf.iter().all(|&b| b == 0), "partial refused range");
                        break;
                    }
                }
            }
        }
        assert_eq!(count[writers[0]], WANTED);
        assert!((1..WANTED).contains(&count[writers[1]]));
        for tag in order {
            disks[tag].1.sync_all().unwrap();
        }
        let mut owner = pool.child.take().unwrap();
        owner.kill().unwrap();
        assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
        drop(disks);
        success(Command::new("umount").arg(&pool.mount).output().unwrap());
        pool.mount_again(&[]);
        assert_eq!(fs::read(&marker).unwrap(), b"independently committed file");
        let disks = endpoints(&pool, mixed);
        let mut expected = vec![0u8; MIB];
        for (tag, (_, fd)) in disks.iter().enumerate() {
            for i in 0..count[tag] {
                fd.read_exact_at(buf, (i * MIB) as u64).unwrap();
                content(tag, i, &mut expected);
                assert!(buf == expected.as_slice(), "{suffix} writer {tag} MiB {i}");
            }
            for i in [count[tag], WANTED + 1] {
                fd.read_exact_at(buf, (i * MIB) as u64).unwrap();
                assert!(
                    buf.iter().all(|&b| b == 0),
                    "{suffix} writer {tag} guard {i}"
                );
            }
        }
        // Close data descriptors first; clients remain live while the owner drains.
        let [(ca, a), (cb, b)] = disks;
        drop((a, b));
        pool.export();
        drop((ca, cb));
    }
    fs::remove_dir_all(work).unwrap();
}

fn detach_volume(pool: &Pool<'_>, mut client: AttachClient, name: &str) {
    success(
        ctl()
            .args(["volume", "detach", &format!("{}/{name}", pool.name)])
            .output()
            .unwrap(),
    );
    assert!(client.0.wait().unwrap().success());
}

fn create_volume_pressure_pool(pool: &Pool<'_>, peer: Option<&std::path::Path>) {
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(96 << 20)
        .unwrap();
    let mut create = pool.create();
    if let Some(path) = peer {
        File::create(path).unwrap().set_len(96 << 20).unwrap();
        create.arg(path).args(["--redundancy", "replicated=2"]);
    }
    json(create.arg("--no-mount"));
    json(
        ctl()
            .args([
                "volume",
                "create",
                &format!("{}/a", pool.name),
                "--size",
                "117440512",
                "--devices",
            ])
            .arg(&pool.member)
            .args(peer),
    );
}

fn fill_volume(vol: &File, buf: &mut [u8]) -> usize {
    let mut count = 0;
    for i in 0..112 {
        content(1, i, buf);
        match vol.write_at(buf, (i * MIB) as u64) {
            Ok(n) => {
                assert_eq!(n, MIB);
                count += 1;
            }
            Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => break,
            Err(e) => panic!("volume write {i}: {e}"),
        }
    }
    assert!((1..112).contains(&count));
    vol.sync_all().unwrap();
    count
}

#[test]
#[ignore = "requires isolated Linux FUSE, ublk, and writable Pool runtime directories"]
fn synced_preallocation_survives_a_sibling_volume_fill() {
    let work = tempfile::tempdir().unwrap().keep();
    let mut pool = Pool::new(&work, "preallocation");
    create_volume_pressure_pool(&pool, None);
    pool.mount_again(&[]);
    let file = pool.mount.join("reserved");
    let promised = File::create(&file).unwrap();
    rustix::fs::fallocate(&promised, rustix::fs::FallocateFlags::empty(), 0, 16 << 20).unwrap();
    promised.sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    drop(promised);
    pool.export();
    pool.mount_again(&[]);

    let (client, vol) = attach(&pool, "a", 0);
    let promised = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(&file)
        .unwrap();
    let mut storage = vec![0_u8; MIB + 4095];
    let start = storage.as_ptr().align_offset(4096);
    let buf = &mut storage[start..start + MIB];
    let count = fill_volume(&vol, buf);
    for i in 0..16 {
        content(2, i, buf);
        promised.write_all_at(buf, (i * MIB) as u64).unwrap();
    }
    promised.sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    drop((promised, vol, client));
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&[]);
    let (client, vol) = attach(&pool, "a", 0);
    let promised = File::open(file).unwrap();
    assert_eq!(promised.metadata().unwrap().len(), 16 << 20);
    let mut expected = vec![0; MIB];
    for (tag, fd, len) in [(1, &vol, count), (2, &promised, 16)] {
        for i in 0..len {
            content(tag, i, &mut expected);
            fd.read_exact_at(buf, (i * MIB) as u64).unwrap();
            assert!(buf == expected.as_slice(), "carrier {tag} at MiB {i}");
        }
    }
    vol.read_exact_at(buf, (count * MIB) as u64).unwrap();
    assert!(buf.iter().all(|&b| b == 0));
    drop((vol, promised));
    detach_volume(&pool, client, "a");
    pool.export();
    drop(pool);
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires isolated Linux FUSE, ublk, and writable Pool runtime directories"]
fn parent_and_child_grants_survive_a_sibling_volume_fill() {
    spend_parent_and_child_grants(false);
}

#[test]
#[ignore = "requires isolated Linux FUSE, ublk, and writable Pool runtime directories"]
fn parent_and_child_grants_survive_a_mirrored_volume_fill() {
    spend_parent_and_child_grants(true);
}

fn spend_parent_and_child_grants(mirrored: bool) {
    const GRANT: usize = 8 * MIB;
    let work = tempfile::tempdir().unwrap().keep();
    let mut pool = Pool::new(&work, "twogrants");
    let peer = work.join("second.img");
    let peers = [peer.as_path()];
    let peers = if mirrored { &peers[..] } else { &[] };
    create_volume_pressure_pool(&pool, peers.first().copied());
    pool.mount_again_on(&[], peers);
    let child = format!("{}/child", pool.name);
    json(ctl().args(["fs", "mk", &child]));
    let dirs = [pool.mount.clone(), pool.mount.join("child")];
    let paths = dirs.each_ref().map(|dir| dir.join("reserved"));
    let check = |pool: &Pool<'_>, spent: [usize; 2]| {
        let status = super::ready_pool_status(&pool.name);
        assert_eq!(status["health"], "Online");
        assert_eq!(status["members_missing"], 0);
        assert_eq!(status["members_present"], 1 + peers.len());
        for (i, dataset) in [&pool.name, &child].into_iter().enumerate() {
            assert_eq!(
                success(
                    Command::new("findmnt")
                        .args(["-rn", "-o", "FSTYPE", "-M"])
                        .arg(&dirs[i])
                        .output()
                        .unwrap()
                ),
                b"fuse\n"
            );
            assert_eq!(
                json(ctl().args(["fs", "get", dataset, "space.reserved"]))["value"].as_u64(),
                Some((GRANT - spent[i]) as u64)
            );
        }
    };
    for (path, dir) in paths.iter().zip(&dirs) {
        let f = File::create(path).unwrap();
        rustix::fs::fallocate(&f, rustix::fs::FallocateFlags::empty(), 0, GRANT as u64).unwrap();
        f.sync_all().unwrap();
        File::open(dir).unwrap().sync_all().unwrap();
    }
    pool.export();
    pool.mount_again_on(&[], peers);
    check(&pool, [0; 2]);
    let (client, vol) = attach(&pool, "a", 0);
    let mut storage = vec![0_u8; MIB + 4095];
    let start = storage.as_ptr().align_offset(4096);
    let buf = &mut storage[start..start + MIB];
    let blocks = fill_volume(&vol, buf);
    let files = paths.each_ref().map(|p| {
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(p)
            .unwrap()
    });
    let mut spent = [0; 2];
    let mut round = 0usize;
    // Distinct, incompressible bytes per file and offset. Read the entire grant
    // after the kill even if a direct write was refused partway through it.
    let payload = |slot: usize, offset: usize, data: &mut [u8]| {
        let mut h = blake3::Hasher::new();
        h.update(&[slot as u8]);
        h.update(&(offset as u64).to_le_bytes());
        h.finalize_xof().fill(data);
    };
    'spend: while spent[1] < GRANT {
        for (i, file) in files.iter().enumerate() {
            let len = (4096usize << (round % 2)).min(GRANT - spent[i]);
            payload(i, spent[i], &mut buf[..len]);
            match file.write_at(&buf[..len], spent[i] as u64) {
                Ok(n) => assert_eq!(n, len),
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => break 'spend,
                Err(e) => panic!("file {i} offset {}: {e}", spent[i]),
            }
            file.sync_all().unwrap();
            spent[i] += len;
        }
        round += 1;
    }
    eprintln!("volume synced {blocks} MiB, file prefixes {spent:?}");
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    drop((files, vol, client));
    // The FUSE trees are disconnected. Detach the root and its child without
    // traversing either of them; reimport and authenticate the new block owner.
    success(
        Command::new("umount")
            .args(["--lazy", "--no-canonicalize"])
            .arg(&pool.mount)
            .output()
            .unwrap(),
    );
    pool.mount_again_on(&[], peers);
    let (client, vol) = attach(&pool, "a", 0);
    check(&pool, spent);
    let mut expected = vec![0; MIB];
    for i in 0..=blocks {
        if i < blocks {
            content(1, i, &mut expected);
        } else {
            expected.fill(0);
        }
        vol.read_exact_at(buf, (i * MIB) as u64).unwrap();
        assert!(buf == expected.as_slice(), "volume at MiB {i}");
    }
    for (i, path) in paths.iter().enumerate() {
        let file = File::open(path).unwrap();
        assert_eq!(file.metadata().unwrap().len(), GRANT as u64);
        let mut offset = 0;
        for round in 0usize.. {
            let len = (4096usize << (round % 2)).min(GRANT - offset);
            if offset < spent[i] {
                payload(i, offset, &mut expected[..len]);
            } else {
                expected[..len].fill(0);
            }
            file.read_exact_at(&mut buf[..len], offset as u64).unwrap();
            assert!(buf[..len] == expected[..len], "file {i} at {offset}");
            offset += len;
            if offset == GRANT {
                break;
            }
        }
    }
    drop(vol);
    detach_volume(&pool, client, "a");
    pool.export();
    drop(pool);
    fs::remove_dir_all(work).unwrap();
    assert_eq!(
        spent, [GRANT; 2],
        "grants not payable after {blocks} synced volume MiB"
    );
}

#[path = "erasure_shared_space.rs"]
mod erasure;
