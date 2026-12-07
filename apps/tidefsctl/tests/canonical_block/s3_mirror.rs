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
    let floor = pool.write_volume(VOL, 0, &data.0).unwrap().generation.get();
    drop(pool);
    let command = |url: &str| {
        let mut c = export_command(&member, VOL, floor, None);
        c.arg("--pack-copy-dir")
            .arg(&local)
            .args([
                "--pack-bytes",
                "12288",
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
    let (server, dev, _) = ublk::wait_for_export(Server(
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
    let _gw = start();
    wait(&mut || same(&missing));
    assert_eq!(missing, packs()); // no new write or pack
    for n in &missing {
        fs::remove_file(local.join(n)).unwrap();
    }
    got.0.fill(0xff);
    disk.read_exact_at(&mut got.0, 0).unwrap();
    assert_eq!(got.0, data.0);
    drop(disk);
    drop(dev);
    stop_export(server);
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
