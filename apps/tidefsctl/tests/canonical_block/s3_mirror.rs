// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt},
    },
    process::Stdio,
};

#[test]
#[ignore = "requires isolated Linux ublk and explicit TIDEFS_TEST_VERSITYGW executable"]
fn gateway_outage_and_repair_on_one_open_device() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let gateway = std::env::var_os("TIDEFS_TEST_VERSITYGW").unwrap();
    let d = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let member = d.path().join("member");
    let local = d.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&local).unwrap();
    let root = d.path().join("gateway");
    let bucket = "tidefs-test";
    let remote = root.join(bucket).join("node");
    fs::create_dir_all(root.join(bucket)).unwrap();
    let key = || {
        let mut b = [0; 24];
        File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut b)
            .unwrap();
        b.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let (login, password) = (key(), key());
    let netrc = d.path().join("session.netrc");
    writeln!(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&netrc)
            .unwrap(),
        "machine 127.0.0.1 login {login} password {password}"
    )
    .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let start = || {
        let mut child = Server(
            Command::new(&gateway)
                .env_clear()
                .current_dir(d.path())
                .env("HOME", d.path())
                .env("ROOT_ACCESS_KEY_ID", &login)
                .env("ROOT_SECRET_ACCESS_KEY", &password)
                .args(["--port", &addr.to_string(), "posix"])
                .arg(&root)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let until = Instant::now() + Duration::from_secs(8);
        while TcpStream::connect(addr).is_err() {
            assert!(
                child.0.try_wait().unwrap().is_none() && Instant::now() < until,
                "gateway did not start"
            );
            thread::sleep(Duration::from_millis(10));
        }
        child
    };
    #[repr(align(4096))]
    struct Pages([u8; 12288]);
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    pool.create_volume(VOL, 16384).unwrap();
    let mut data = Pages([0x4a; 12288]);
    let source = pool.write_volume(VOL, 0, &data.0).unwrap();
    let captured = data.0;
    drop(pool);
    let snapshot = [0x73; 16];
    let floor = LocalPool::snapshot_volume_offline(&member, ID, source.generation.get(), VOL, snapshot)
        .unwrap()
        .generation
        .get();
    let command = |url: &str| {
        let mut c = export_command(&member, VOL, floor, None);
        c.arg("--pack-copy-dir")
            .arg(&local)
            .args([
                "--pack-bytes",
                "12288",
                "--units",
                "raw",
                "--pack-follow",
                "--s3-read-fallback",
                "--s3-region",
                "us-east-1",
                "--s3-mirror",
                url,
                "--s3-netrc",
            ])
            .arg(&netrc);
        c
    };
    let before = fs::read(&member).unwrap();
    expect_refused(
        command("http://example.invalid/bucket"),
        "invalid S3 endpoint",
    );
    assert_eq!(before, fs::read(&member).unwrap());
    use std::os::unix::fs::PermissionsExt;
    let url = format!("http://{addr}/{bucket}/node");
    fs::set_permissions(&netrc, fs::Permissions::from_mode(0o644)).unwrap();
    expect_refused(command(&url), "private, owner-held S3 netrc");
    assert_eq!(before, fs::read(&member).unwrap());
    fs::set_permissions(&netrc, fs::Permissions::from_mode(0o600)).unwrap();
    let gw = start();
    let log = d.path().join("attach.log");
    let (server, dev, sys) = ublk::wait_for_export(Server(
        command(&url)
            .stderr(Stdio::from(File::create(&log).unwrap()))
            .spawn()
            .unwrap(),
    ));
    let disk = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    let diskseq = || fs::read_to_string(sys.join("diskseq")).unwrap();
    let original = diskseq();
    let packs = || {
        fs::read_dir(&local)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<BTreeSet<_>>()
    };
    let wait = |pred: &mut dyn FnMut() -> bool| {
        let end = Instant::now() + Duration::from_secs(30);
        while !pred() {
            assert!(
                Instant::now() < end,
                "pack transition timed out: {}",
                fs::read_to_string(&log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    let same = |names: &BTreeSet<std::ffi::OsString>| {
        names.iter().all(|n| {
            fs::read(local.join(n))
                .is_ok_and(|l| l.len() == 12288 && fs::read(remote.join(n)).is_ok_and(|r| l == r))
        })
    };
    wait(&mut || {
        let n = packs();
        n.len() == 2 && same(&n)
    });
    let old = packs();
    let mut got = Pages([0; 12288]);
    wait_for_pack_read(&local.join(old.first().unwrap()), || {
        disk.read_exact_at(&mut got.0, 0).unwrap();
        assert_eq!(got.0, data.0);
    });
    drop(gw); // Only the S3 service stops; server, device and member stay open.
    data.0 = std::array::from_fn(|i| (i % 251) as u8);
    disk.write_all_at(&data.0, 0).unwrap();
    disk.sync_all().unwrap();
    wait(&mut || {
        let n = packs();
        n.len() == 2 && old.is_disjoint(&n)
    });
    let missing = packs();
    assert!(missing.iter().all(|n| !remote.join(n).exists()));
    disk.read_exact_at(&mut got.0, 0).unwrap();
    assert_eq!(got.0, data.0);
    let gw = start();
    wait(&mut || same(&missing));
    assert_eq!(missing, packs()); // no new write or pack
    for n in &missing {
        fs::remove_file(local.join(n)).unwrap();
    }
    got.0.fill(0xff);
    disk.read_exact_at(&mut got.0, 0).unwrap();
    assert_eq!(got.0, data.0);
    assert_eq!(diskseq(), original);
    drop(disk);
    drop(dev);
    stop_export(server);
    drop(gw);
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    let recovered = reader.recover_pool(floor).unwrap();
    assert_eq!(recovered.read_volume(VOL, 0, 12288).unwrap(), data.0);
    assert_eq!(
        recovered.read_volume_snapshot(VOL, snapshot, 0, 12288).unwrap(),
        captured
    );
    eprintln!("same diskseq {original:?}; separate member reopen with the gateway stopped verified live and snapshot bytes");
    let text = fs::read_to_string(&log).unwrap();
    let st = text
        .lines()
        .find(|l| l.starts_with("auxiliary pack reads="))
        .expect(&text);
    eprintln!("{st}");
    // The test waits for the gateway's exact stored bytes, not for the
    // worker's final readback receipt. The worker tests cover that accounting.
    assert!(st.contains(" s3_frame_reads=0 s3_read_fallbacks=0 "), "{st}");
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn stalled_remote_is_not_consulted_after_a_local_pack_miss() {
    read_with_s3_reply(MirrorReadTrial::HoldRange);
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn held_full_mirror_readback_delays_local_pack_install_not_member_reads() {
    read_with_s3_reply(MirrorReadTrial::Full { hold: true });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn full_mirror_readback_without_a_hold() {
    read_with_s3_reply(MirrorReadTrial::Full { hold: false });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn one_range_rescues_later_frame_of_a_direct_read() {
    read_with_s3_reply(MirrorReadTrial::RescueLaterFrame { valid_reply: true });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn later_frame_refuses_wrong_signed_range() {
    read_with_s3_reply(MirrorReadTrial::RescueLaterFrame { valid_reply: false });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn one_range_rescues_two_adjacent_frames_of_a_direct_read() {
    read_with_s3_reply(MirrorReadTrial::RescuePair { bad_second: false });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn pair_refuses_a_bad_second_frame_without_publishing_the_first() {
    read_with_s3_reply(MirrorReadTrial::RescuePair { bad_second: true });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn split_ranges_rescue_one_direct_block() {
    read_with_s3_reply(MirrorReadTrial::SplitPair { bad_second: false, slow: false });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn split_ranges_reject_corrupt_second_frame() {
    read_with_s3_reply(MirrorReadTrial::SplitPair { bad_second: true, slow: false });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn split_ranges_share_one_deadline() {
    read_with_s3_reply(MirrorReadTrial::SplitPair { bad_second: false, slow: true });
}

#[derive(Clone, Copy)]
enum MirrorReadTrial {
    HoldRange,
    RescueLaterFrame { valid_reply: bool },
    RescuePair { bad_second: bool },
    SplitPair { bad_second: bool, slow: bool },
    Full { hold: bool },
}

fn read_with_s3_reply(trial: MirrorReadTrial) {
    use std::{
        io::{BufRead, BufReader},
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let d = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let member = d.path().join("member");
    let local = d.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&local).unwrap();
    let netrc = d.path().join("netrc");
    let mut secret = [0; 48];
    File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut secret)
        .unwrap();
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    writeln!(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&netrc)
            .unwrap(),
        "machine 127.0.0.1 login {} password {}",
        hex(&secret[..24]),
        hex(&secret[24..]),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let pair_control = std::env::var_os("TIDEFS_TEST_RANGE_PAIR_CONTROL");
    let pair = matches!(trial, MirrorReadTrial::RescuePair { .. });
    let split = matches!(trial, MirrorReadTrial::SplitPair { .. });
    let slow = matches!(trial, MirrorReadTrial::SplitPair { slow: true, .. });
    assert!(pair_control.is_none() || pair || split);
    let pair_width = if pair && pair_control.is_none() { 8192 } else { 4096 };
    let rejected = pair_control.is_some() || matches!(trial,
        MirrorReadTrial::RescueLaterFrame { valid_reply: false } |
        MirrorReadTrial::RescuePair { bad_second: true } |
        MirrorReadTrial::SplitPair { bad_second: true, .. } | MirrorReadTrial::SplitPair { slow: true, .. });
    let ranges = Arc::new(AtomicUsize::new(0));
    let counted = ranges.clone();
    let readbacks = Arc::new(AtomicUsize::new(0));
    let full_gets = readbacks.clone();
    let range_start = Arc::new(AtomicUsize::new(0));
    let first_start = range_start.clone();
    let (end, stopped) = std::sync::mpsc::channel::<()>();
    let (held, holding) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let proxy = thread::spawn(move || {
        let mut objects = std::collections::BTreeMap::new();
        let mut stalled = None;
        let mut first_object = None;
        loop {
            match stopped.try_recv() {
                Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                Err(std::sync::mpsc::TryRecvError::Empty) => (),
            }
            let (socket, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(e) => panic!("loopback accept: {e}"),
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut fields = line.split_whitespace();
            let method = fields.next().unwrap();
            let key = fields.next().unwrap().to_owned();
            assert!(key.starts_with("/bucket/"));
            let mut length = 0;
            let mut signed = false;
            let mut create_only = false;
            let mut range = None;
            loop {
                let mut header = String::new();
                assert!(reader.read_line(&mut header).unwrap() > 0);
                if header == "\r\n" {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                let value = value.trim();
                match name.to_ascii_lowercase().as_str() {
                    "authorization" => signed = value.starts_with("AWS4-HMAC-SHA256 "),
                    "content-length" => length = value.parse::<usize>().unwrap(),
                    "if-none-match" => create_only = value == "*",
                    "range" => range = Some(value.to_owned()),
                    _ => (),
                }
            }
            assert!(signed);
            if method == "PUT" {
                assert!(create_only && range.is_none() && length == 12288);
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                assert!(objects.insert(key, bytes).is_none());
                reader
                    .into_inner()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            } else {
                assert_eq!(method, "GET");
                let bytes = &objects[&key];
                let mut socket = reader.into_inner();
                if let Some(range) = range {
                    let first_range = counted.fetch_add(1, Ordering::SeqCst) == 0;
                    if matches!(trial, MirrorReadTrial::HoldRange) {
                        assert!(stalled.is_none(), "more than one optional probe on control");
                        stalled = Some(socket);
                        continue;
                    }
                    let (lo, hi) = range
                        .strip_prefix("bytes=")
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    let (lo, hi) = (lo.parse::<usize>().unwrap(), hi.parse::<usize>().unwrap());
                    assert_eq!(hi - lo + 1, pair_width);
                    if first_range {
                        first_start.store(lo, Ordering::SeqCst);
                        first_object = Some(key);
                        if slow {
                            thread::sleep(Duration::from_millis(1250));
                        }
                    } else if split {
                        assert_ne!(first_object.as_ref(), Some(&key));
                        assert_eq!(lo, 4096);
                        if slow {
                            assert!(stalled.is_none());
                            stalled = Some(socket);
                            continue;
                        }
                    }
                    write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Length: {pair_width}\r\nContent-Range: bytes {lo}-{hi}/{}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                    let body_start = if matches!(trial, MirrorReadTrial::RescueLaterFrame { valid_reply: false }) {
                        4096
                    } else {
                        lo
                    };
                    let mut reply = bytes[body_start..body_start + pair_width].to_vec();
                    if matches!(trial, MirrorReadTrial::RescuePair { bad_second: true }) && pair_width == 8192 {
                        reply[4096 + tidefs_canonical_frame::HEADER_BYTES] ^= 0xff;
                    }
                    if !first_range && matches!(trial, MirrorReadTrial::SplitPair { bad_second: true, .. }) {
                        reply[tidefs_canonical_frame::HEADER_BYTES] ^= 0xff;
                    }
                    socket.write_all(&reply).unwrap();
                } else {
                    if let MirrorReadTrial::Full { hold } = trial {
                        if objects.len() == 2 {
                            held.send(()).unwrap();
                            if hold {
                                released.recv_timeout(Duration::from_secs(8)).unwrap();
                            }
                        }
                    }
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    )
                    .unwrap();
                    socket.write_all(bytes).unwrap();
                    full_gets.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    });

    let expected: [u8; 12288] = std::array::from_fn(|i| (i % 251) as u8);
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 160 * 4096).unwrap();
    pool.create_volume(VOL, 16384).unwrap();
    let floor = pool
        .write_volume(VOL, 0, &expected)
        .unwrap()
        .generation
        .get();
    drop(pool);
    let log = d.path().join("attach.log");
    let mut command = export_command(&member, VOL, floor, None);
    command.args(["--units", "raw"])
        .arg("--pack-copy-dir")
        .arg(&local)
        .args([
            "--pack-bytes", "12288", "--s3-read-fallback", "--s3-region", "us-east-1",
            "--s3-mirror", &format!("http://{addr}/bucket"), "--s3-netrc",
        ])
        .arg(&netrc);
    let control = std::env::var_os("TIDEFS_TEST_OPTIONAL_RANGE_CONTROL");
    if let Some(binary) = control.as_ref().or(pair_control.as_ref()) {
        assert!(pair || split || matches!(trial, MirrorReadTrial::HoldRange));
        let mut old = Command::new(binary);
        old.args(command.get_args());
        command = old;
    }
    let server = Server(command.stderr(Stdio::from(File::create(&log).unwrap()))
        .spawn().unwrap());
    let (server, dev, _) = ublk::wait_for_export(server);
    let direct = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    if matches!(trial, MirrorReadTrial::Full { .. }) {
        holding.recv_timeout(Duration::from_secs(8)).unwrap();
    }
    let until = Instant::now() + Duration::from_secs(10);
    let packs = loop {
        let paths: Vec<_> = fs::read_dir(&local)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        if paths.len() == 2
            && paths
                .iter()
                .all(|p| fs::metadata(p).is_ok_and(|m| m.len() == 12288))
        {
            break paths;
        }
        assert!(
            Instant::now() < until,
            "pack build: {}",
            fs::read_to_string(&log).unwrap()
        );
        thread::sleep(Duration::from_millis(10));
    };
    #[repr(align(4096))]
    struct Pages([u8; 12288]);
    let mut all = Pages([0; 12288]);
    let mut read_all = || {
        all.0.fill(0);
        direct.read_exact_at(&mut all.0, 0).unwrap_or_else(|error| {
            panic!("direct read: {error}; attach log: {}", fs::read_to_string(&log).unwrap())
        });
        assert_eq!(all.0, expected);
    };
    if let MirrorReadTrial::Full { hold } = trial {
        use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
        for path in &packs {
            inotify::add_watch(&watch, path, WatchFlags::OPEN).unwrap();
        }
        let mut buf = [std::mem::MaybeUninit::uninit(); 512];
        let mut events = inotify::Reader::new(&watch, &mut buf);
        // Both sealed files exist and the packer has already opened its
        // upload descriptors. A foreground read still opens neither file.
        let start = Instant::now();
        for _ in 0..3 {
            read_all();
        }
        let during = start.elapsed();
        assert_eq!(ranges.load(Ordering::SeqCst), 0);
        if hold {
            assert!(matches!(events.next(), Err(rustix::io::Errno::WOULDBLOCK)));
            release.send(()).unwrap();
        }
        eprintln!("three exact direct reads at the final full mirror GET (held={hold}): {during:?}");
    }
    // The one-shot worker also opens the local inodes to send their bytes.
    // Wait for both full GETs before watching foreground use of those inodes.
    let deadline = Instant::now() + Duration::from_secs(8);
    while readbacks.load(Ordering::SeqCst) < packs.len() {
        assert!(Instant::now() < deadline, "mirror readback: {}", fs::read_to_string(&log).unwrap());
        thread::sleep(Duration::from_millis(5));
    }
    for path in &packs {
        wait_for_pack_read(path, &mut read_all);
    }
    if matches!(trial, MirrorReadTrial::Full { .. }) {
        assert_eq!(ranges.load(Ordering::SeqCst), 0);
    } else if pair || split || matches!(trial, MirrorReadTrial::RescueLaterFrame { .. }) {
        use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
        let media = OpenOptions::new().read(true).write(true).open(&member).unwrap();
        let image = fs::read(&member).unwrap();
        let first = usize::from(!pair);
        let offset = if split { 4096 } else { 0 };
        let mut damaged = Vec::new();
        for q in first..if split { 3 } else { 2 } {
            let payload = &expected[q * MAX_PAYLOAD..(q + 1) * MAX_PAYLOAD];
            let mut offsets = image.chunks_exact(FRAME_BYTES).enumerate()
                .filter_map(|(i, f)| (f[HEADER_BYTES..] == *payload).then_some((i * FRAME_BYTES + HEADER_BYTES) as u64));
            let at = offsets.next().unwrap();
            assert!(offsets.next().is_none());
            damaged.push((at, payload[0]));
        }
        for path in packs {
            fs::remove_file(path).unwrap();
        }
        for &(at, original) in &damaged {
            media.write_all_at(&[original ^ 0xff], at).unwrap();
        }
        media.sync_all().unwrap();
        #[repr(align(4096))]
        struct Page([u8; 4096]);
        let mut got = Page([0xcc; 4096]);
        let began = Instant::now();
        let read = direct.read_at(&mut got.0, offset);
        let elapsed = began.elapsed();
        for &(at, original) in &damaged {
            media.write_all_at(&[original], at).unwrap();
        }
        media.sync_all().unwrap();
        let start = range_start.load(Ordering::SeqCst);
        let count = ranges.load(Ordering::SeqCst);
        eprintln!("cross-frame direct read: {read:?}, signed requests: {count}, first range: {start}, length: {pair_width}, elapsed: {elapsed:?}");
        assert_eq!((count, start), (if split && pair_control.is_none() { 2 } else { 1 },
                                   (first + 1) * FRAME_BYTES));
        if slow {
            assert!(elapsed >= Duration::from_millis(1850) && elapsed < Duration::from_millis(2900),
                    "split foreground deadline: {elapsed:?}");
        }
        if rejected {
            assert_eq!(read.unwrap_err().raw_os_error(), Some(libc::EIO));
            assert_eq!(got.0, [0xcc; 4096]);
        } else {
            assert_eq!(read.unwrap(), got.0.len());
            assert_eq!(got.0, expected[offset as usize..offset as usize + 4096]);
        }
    } else {
        for path in packs {
            fs::remove_file(path).unwrap();
        }
        let start = Instant::now();
        read_all();
        let first = start.elapsed();
        for _ in 0..3 {
            read_all();
        }
        let count = ranges.load(Ordering::SeqCst);
        assert_eq!(count, usize::from(control.is_some()));
        if control.is_some() {
            assert!(first >= Duration::from_millis(1800), "first read: {first:?}");
        }
        eprintln!("four exact direct reads: {count} signed range GETs; first read {first:?}");
    }
    drop(direct);
    drop(dev);
    if rejected {
        // The rejected frame fences the owner, including its final flush.
        assert_eq!(ublk::terminate_export(server).code(), Some(1));
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("final flush failed (I/O error: member storage: WriterFenced)"), "{text}");
    } else {
        stop_export(server);
    }
    end.send(()).unwrap();
    proxy.join().unwrap();
    let text = fs::read_to_string(log).unwrap();
    if (pair || split) && !rejected {
        assert!(text.contains("s3_frame_reads=2 s3_read_fallbacks=0"), "{text}");
    }
    if matches!(trial, MirrorReadTrial::Full { .. }) {
        assert!(text.contains("s3_frame_reads=0 s3_read_fallbacks=0"), "{text}");
        assert!(
            text.contains("remote_verified_bytes=24576 remote_failures=0"),
            "{text}"
        );
    }
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        reader
            .recover_pool(floor)
            .unwrap()
            .read_volume(VOL, 0, expected.len())
            .unwrap(),
        expected
    );
}
