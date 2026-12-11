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
    let count = |key: &str| {
        st.split_whitespace()
            .find_map(|s| s.strip_prefix(key))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    assert_eq!(count("remote_verified_bytes="), 49152);
    assert!(count("s3_frame_reads=") > 0, "{st}");
    assert_eq!(count("s3_read_fallbacks="), 0, "{st}");
    assert!(
        count("remote_failures=") >= 2 && count("remote_retries=") >= 2,
        "{st}"
    );
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn stalled_range_prefers_member_on_subsequent_direct_reads() {
    read_with_s3_reply(MirrorReadTrial::HoldRange);
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn unavailable_range_prefers_member_but_rescues_damaged_data() {
    read_with_s3_reply(MirrorReadTrial::UnavailableRange);
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn refused_connection_prefers_member_but_rescues_damaged_data() {
    read_with_s3_reply(MirrorReadTrial::RefusedConnection);
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn missing_range_prefers_member_only_for_that_pack() {
    read_with_s3_reply(MirrorReadTrial::MissingRange { both: false });
}

#[test]
#[ignore = "requires isolated Linux ublk and /usr/bin/curl with SigV4"]
fn two_missing_ranges_do_not_displace_each_other() {
    read_with_s3_reply(MirrorReadTrial::MissingRange { both: true });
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

#[derive(Clone, Copy)]
enum MirrorReadTrial {
    HoldRange,
    UnavailableRange,
    RefusedConnection,
    MissingRange { both: bool },
    RescueLaterFrame { valid_reply: bool },
    Full { hold: bool },
}

fn read_with_s3_reply(trial: MirrorReadTrial) {
    use std::{
        io::{BufRead, BufReader},
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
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
    let ranges = Arc::new(AtomicUsize::new(0));
    let counted = ranges.clone();
    let readbacks = Arc::new(AtomicUsize::new(0));
    let full_gets = readbacks.clone();
    let missing_range = matches!(trial, MirrorReadTrial::MissingRange { .. });
    let both_missing = matches!(trial, MirrorReadTrial::MissingRange { both: true });
    let later_rescue = matches!(trial, MirrorReadTrial::RescueLaterFrame { .. });
    let range_start = Arc::new(AtomicUsize::new(0));
    let first_start = range_start.clone();
    let restored = Arc::new(AtomicBool::new(false));
    let store_has_object = restored.clone();
    let (end, stopped) = std::sync::mpsc::channel::<()>();
    let (held, holding) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let (listen, listen_requests) = std::sync::mpsc::channel::<bool>();
    let (changed, listen_changed) = std::sync::mpsc::channel::<()>();
    let proxy = thread::spawn(move || {
        let mut listener = Some(listener);
        let mut objects = std::collections::BTreeMap::new();
        // Keep the first connection open without sending any response, even
        // while handling other connections. Only the client timeout ends it.
        let mut stalled = None;
        let mut missing_key = None;
        loop {
            match stopped.try_recv() {
                Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                Err(std::sync::mpsc::TryRecvError::Empty) => (),
            }
            if let Ok(serve) = listen_requests.try_recv() {
                listener = if serve {
                    let socket = TcpListener::bind(addr).unwrap();
                    socket.set_nonblocking(true).unwrap();
                    Some(socket)
                } else {
                    None
                };
                changed.send(()).unwrap();
            }
            let Some(listener) = &listener else {
                thread::sleep(Duration::from_millis(2));
                continue;
            };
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
                    if missing_range {
                        if first_range {
                            missing_key = Some(key.clone());
                        }
                        if (both_missing || missing_key.as_ref() == Some(&key)) && !store_has_object.load(Ordering::SeqCst) {
                            socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                            continue;
                        }
                    } else if first_range && !later_rescue && !matches!(trial, MirrorReadTrial::RefusedConnection) {
                        if matches!(trial, MirrorReadTrial::UnavailableRange) {
                            socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                        } else {
                            stalled = Some(socket);
                        }
                        continue;
                    }
                    let (lo, hi) = range
                        .strip_prefix("bytes=")
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    let (lo, hi) = (lo.parse::<usize>().unwrap(), hi.parse::<usize>().unwrap());
                    assert!(hi - lo + 1 == 4096);
                    if first_range {
                        first_start.store(lo, Ordering::SeqCst);
                    }
                    assert!(!matches!(trial, MirrorReadTrial::HoldRange) || stalled.is_some());
                    write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Length: 4096\r\nContent-Range: bytes {lo}-{hi}/{}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
                    let body_start = if matches!(trial, MirrorReadTrial::RescueLaterFrame { valid_reply: false }) {
                        4096
                    } else {
                        lo
                    };
                    socket.write_all(&bytes[body_start..body_start + 4096]).unwrap();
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
    let trace = d.path().join("pack-opens");
    let traced = matches!(trial, MirrorReadTrial::MissingRange { both: false })
        && std::env::var_os("TIDEFS_TEST_TRACE_MISSING_OPENS").is_some();
    let mut command = export_command(&member, VOL, floor, None);
    command.args(["--units", "raw"])
        .arg("--pack-copy-dir")
        .arg(&local)
        .args([
            "--pack-bytes", "12288", "--s3-read-fallback", "--s3-region", "us-east-1",
            "--s3-mirror", &format!("http://{addr}/bucket"), "--s3-netrc",
        ])
        .arg(&netrc);
    if traced {
        let mut wrapper = Command::new("strace");
        wrapper.args(["-D", "-ff", "-qq", "-y", "-e", "trace=openat", "-o"])
            .arg(&trace)
            .arg(command.get_program())
            .args(command.get_args());
        command = wrapper;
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
    let mut healthy_range_count = None;
    if matches!(trial, MirrorReadTrial::Full { .. }) {
        assert_eq!(ranges.load(Ordering::SeqCst), 0);
    } else if let MirrorReadTrial::RescueLaterFrame { valid_reply } = trial {
        use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
        let payload = &expected[MAX_PAYLOAD..2 * MAX_PAYLOAD];
        let media = OpenOptions::new().read(true).write(true).open(&member).unwrap();
        let image = fs::read(&member).unwrap();
        let mut offsets = image.chunks_exact(FRAME_BYTES).enumerate()
            .filter_map(|(i, f)| (f[HEADER_BYTES..] == *payload).then_some((i * FRAME_BYTES + HEADER_BYTES) as u64));
        let at = offsets.next().unwrap();
        assert!(offsets.next().is_none());
        for path in packs {
            fs::remove_file(path).unwrap();
        }
        media.write_all_at(&[payload[0] ^ 0xff], at).unwrap();
        media.sync_all().unwrap();
        #[repr(align(4096))]
        struct Page([u8; 4096]);
        let mut got = Page([0; 4096]);
        let read = direct.read_at(&mut got.0, 0);
        media.write_all_at(&payload[..1], at).unwrap();
        media.sync_all().unwrap();
        let start = range_start.load(Ordering::SeqCst);
        let count = ranges.load(Ordering::SeqCst);
        eprintln!("cross-frame direct read: {read:?}, signed requests: {count}, first range: {start}");
        assert_eq!((count, start), (1, 8192));
        if valid_reply {
            assert_eq!(read.unwrap(), got.0.len());
            assert_eq!(got.0, expected[..4096]);
        } else {
            assert_eq!(read.unwrap_err().raw_os_error(), Some(libc::EIO));
        }
    } else {
        #[repr(align(4096))]
        struct Page([u8; 4096]);
        let mut got = Page([0; 4096]);
        let mut check = |offset: usize| {
            got.0.fill(0);
            direct.read_exact_at(&mut got.0, offset as u64).unwrap();
            assert_eq!(got.0, expected[offset..offset+4096]);
        };
        let refused = matches!(trial, MirrorReadTrial::RefusedConnection);
        let damaged_at = matches!(trial,
            MirrorReadTrial::UnavailableRange | MirrorReadTrial::RefusedConnection | MirrorReadTrial::MissingRange { .. }
        ).then(|| {
            use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
            let (path, frame) = packs.iter().find_map(|p| {
                let bytes = fs::read(p).unwrap();
                bytes[FRAME_BYTES..].chunks_exact(FRAME_BYTES)
                    .find(|f| f[HEADER_BYTES..] == expected[..MAX_PAYLOAD])
                    .map(|frame| (p.clone(), frame.to_vec()))
            }).unwrap();
            let image = fs::read(&member).unwrap();
            let mut offsets = image.chunks_exact(FRAME_BYTES).enumerate()
                .filter_map(|(i, f)| (f == frame).then_some((FRAME_BYTES * i + HEADER_BYTES) as u64));
            let at = offsets.next().unwrap();
            assert!(offsets.next().is_none());
            (path, at)
        });
        let held_pack = d.path().join("held-original-pack");
        for path in packs {
            if missing_range && !both_missing && damaged_at.as_ref().is_some_and(|(selected, _)| *selected == path) {
                fs::rename(path, &held_pack).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
        let count_missing_opens = || {
            let leaf = damaged_at.as_ref().unwrap().0.file_name().unwrap().to_str().unwrap();
            fs::read_dir(d.path()).unwrap().map(|entry| entry.unwrap())
                .filter(|entry| entry.file_name().to_str().unwrap().starts_with("pack-opens."))
                .map(|entry| fs::read_to_string(entry.path()).unwrap().lines()
                    .filter(|line| line.contains(leaf) && line.contains("ENOENT")).count())
                .sum::<usize>()
        };
        if refused {
            listen.send(false).unwrap();
            listen_changed.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(TcpStream::connect(addr).unwrap_err().kind(), std::io::ErrorKind::ConnectionRefused);
        }
        let start = Instant::now();
        check(0);
        let first = start.elapsed();
        if matches!(trial, MirrorReadTrial::HoldRange) {
            assert!(first >= Duration::from_millis(1800), "first read: {first:?}");
        }
        assert_eq!(ranges.load(Ordering::SeqCst), usize::from(!refused));
        let before_opens = traced.then(count_missing_opens);
        assert!(before_opens.is_none_or(|opens| opens > 0), "first miss did not open the pack");
        let start = Instant::now();
        if both_missing {
            check(8192);
        }
        for _ in 0..3 {
            check(0);
            if both_missing {
                check(8192);
            }
        }
        let following = start.elapsed();
        if let Some(before) = before_opens {
            let repeated = count_missing_opens() - before;
            eprintln!("missing local pack opens across three exact repeats: {repeated}");
            let control = std::env::var_os("TIDEFS_TEST_PACK_FIRST_MISSING").is_some();
            assert_eq!(repeated, if control { 3 } else { 0 });
        }
        let healthy_probes = ranges.load(Ordering::SeqCst);
        if refused {
            assert_eq!(healthy_probes, 0, "the endpoint was not listening");
            listen.send(true).unwrap();
            listen_changed.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let expected_probes = if both_missing {
            if std::env::var_os("TIDEFS_TEST_SINGLE_MISSING_RANGE_HINT").is_some() { 8 } else { 2 }
        } else if missing_range && std::env::var_os("TIDEFS_TEST_NO_MISSING_RANGE_HINT").is_some() {
            4
        } else {
            usize::from(!refused)
        };
        assert_eq!(healthy_probes, expected_probes);
        let neighbor_probe = missing_range && !both_missing;
        if neighbor_probe {
            // The neighboring block uses the other pack on the same endpoint.
            let mut other = Page([0; 4096]);
            direct.read_exact_at(&mut other.0, 8192).unwrap();
            assert_eq!(other.0, expected[8192..]);
            assert_eq!(ranges.load(Ordering::SeqCst), healthy_probes + 1);
        }
        if let Some((path, at)) = damaged_at {
            let media = OpenOptions::new().write(true).open(&member).unwrap();
            media.write_all_at(&[expected[0] ^ 1], at).unwrap();
            if neighbor_probe {
                // Restore the exact pinned inode, not a byte-identical new file.
                // Member failure must still allow the local pack before S3.
                fs::rename(&held_pack, &path).unwrap();
                check(0);
                assert_eq!(ranges.load(Ordering::SeqCst), healthy_probes + 1);
                fs::remove_file(path).unwrap();
            }
            if missing_range {
                restored.store(true, Ordering::SeqCst);
            }
            check(0);
            media.write_all_at(&expected[..1], at).unwrap();
            media.sync_all().unwrap();
            assert_eq!(ranges.load(Ordering::SeqCst), healthy_probes + 1 + usize::from(neighbor_probe));
        }
        eprintln!("range requests after {} healthy direct reads: {healthy_probes}", if both_missing { 8 } else { 4 });
        healthy_range_count = Some(healthy_probes);
        eprintln!(
            "direct_first_us={} direct_remaining_us={}",
            first.as_micros(),
            following.as_micros()
        );
    }
    drop(direct);
    drop(dev);
    if matches!(trial, MirrorReadTrial::RescueLaterFrame { valid_reply: false }) {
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
    if let Some(probes) = healthy_range_count {
        let hits = usize::from(!matches!(trial, MirrorReadTrial::HoldRange)) + usize::from(missing_range && !both_missing);
        let falls = if missing_range { probes } else { 1 };
        let attempts = text.lines().find(|line| line.starts_with("auxiliary pack reads=")).expect(&text);
        eprintln!("{attempts}");
        // A refused connection never reaches accept(), so use the owner's
        // completed remote fallback count, not the listener's HTTP count.
        assert!(attempts.contains(&format!("s3_frame_reads={hits} s3_read_fallbacks={falls} ")), "{text}");
    }
}
