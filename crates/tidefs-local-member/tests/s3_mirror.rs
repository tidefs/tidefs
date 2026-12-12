// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tidefs_canonical_frame::{volume_wire::CHUNK, DatasetId};
use tidefs_local_member::{
    AttachedVolume, LocalPool, MemberIdentity, PackDirectory, PackProgress, PackTarget, PackWorker,
    S3Mirror, LABEL_AREA_BYTES,
};
fn key() -> String {
    let mut b = [0; 24];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut b)
        .unwrap();
    b.iter().map(|b| format!("{b:02x}")).collect()
}
fn netrc(path: &Path, login: &str, password: &str) {
    let mut f = fs::OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(path)
        .unwrap();
    writeln!(f, "machine 127.0.0.1 login {login} password {password}").unwrap();
}
fn volume(path: &Path) -> Arc<Mutex<AttachedVolume>> {
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let v = DatasetId([4; 16]);
    let mut p = LocalPool::create_new(path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    p.create_volume(v, 16384).unwrap();
    p.write_volume(v, 0, &[0x4a; 12288]).unwrap();
    drop(p);
    Arc::new(Mutex::new(AttachedVolume::open(path, id, v, 0).unwrap()))
}
fn wait(w: &PackWorker, pred: impl Fn(&PackProgress) -> bool) -> PackProgress {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let st = w.progress().unwrap();
        if pred(&st) {
            return st;
        }
        assert!(Instant::now() < until, "{st:?}");
        thread::sleep(Duration::from_millis(10));
    }
}
fn request(l: &TcpListener) -> (String, bool, Vec<u8>, TcpStream) {
    use std::io::{BufRead, BufReader};
    let (s, _) = l.accept().unwrap();
    s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let mut len = 0;
    let mut conditional = false;
    let mut signed = false;
    loop {
        let mut header = String::new();
        assert!(r.read_line(&mut header).unwrap() > 0);
        if header == "\r\n" {
            break;
        }
        let (k, v) = header.split_once(':').unwrap();
        match k.to_ascii_lowercase().as_str() {
            "content-length" => len = v.trim().parse().unwrap(),
            "authorization" => signed = v.trim().starts_with("AWS4-HMAC-SHA256 "),
            "if-none-match" => conditional = v.trim() == "*",
            _ => (),
        }
    }
    assert!(signed);
    assert!(len <= 12288);
    let mut body = vec![0; len];
    r.read_exact(&mut body).unwrap();
    (line, conditional, body, r.into_inner())
}

#[test]
#[ignore = "requires /usr/bin/curl with SigV4 and a local TCP listener"]
fn a_lost_put_receipt_requires_complete_exact_get_not_just_success() {
    let d = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let cred = d.path().join("netrc");
    netrc(&cred, &key(), &key());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (here, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, gate) = std::sync::mpsc::sync_channel(0);
    let proxy = thread::spawn(move || {
        for i in 0..2 {
            let (put, cond, mut body, mut s) = request(&l);
            assert!(cond && put.starts_with("PUT /bucket/") && body.len() == 12288);
            if i != 0 {
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            }
            drop(s);
            let (get, _, _, mut s) = request(&l);
            assert_eq!(get.strip_prefix("GET "), put.strip_prefix("PUT "));
            if i == 0 {
                here.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(8)).unwrap();
            }
            if i == 1 {
                body[64] ^= 1;
            }
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            s.write_all(&body).unwrap();
        }
    });
    let path = d.path().join("local");
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let v = volume(&d.path().join("member"));
    let w = PackWorker::start_mirrored(
        &v,
        Arc::new(PackDirectory::open(&path).unwrap()),
        PackTarget::from_bytes(12288).unwrap(),
        false,
        Some(Arc::new(
            S3Mirror::new(&format!("http://{addr}/bucket"), "us-east-1", &cred).unwrap(),
        )),
    )
    .unwrap();
    waiting.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(v.lock().unwrap().read(0, 12288).unwrap(), [0x4a; 12288]);
    v.lock().unwrap().flush().unwrap();
    release.send(()).unwrap();
    let st = wait(&w, |p| p.installed);
    proxy.join().unwrap();
    assert_eq!((st.remote_verified_bytes, st.remote_failures), (12288, 1));
    for e in fs::read_dir(&path).unwrap() {
        fs::remove_file(e.unwrap().path()).unwrap();
    }
    assert_eq!(
        AttachedVolume::read_shared(&v, 0, 12288).unwrap(),
        [0x4a; 12288]
    );
    assert_eq!(v.lock().unwrap().remote_read_counts(), (0, 0)); // mirror without opt-in

    assert_eq!(v.lock().unwrap().read(0, 12288).unwrap(), [0x4a; 12288]);
}

#[test]
#[ignore = "requires /usr/bin/curl with SigV4 and a local TCP listener"]
fn mirror_outage_bounds_retries_without_blocking_local_pack_install() {
    const PACKS: usize = 11;
    let d = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let cred = d.path().join("netrc");
    netrc(&cred, &key(), &key());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let proxy = thread::spawn(move || {
        let mut initial = Vec::new();
        for _ in 0..PACKS {
            let (put, conditional, body, mut stream) = request(&l);
            assert!(conditional && put.starts_with("PUT /bucket/") && body.len() == 8192);
            assert!(!initial.contains(&put));
            initial.push(put);
            stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        }
        for expected in &initial {
            let (put, conditional, body, mut stream) = request(&l);
            assert!(conditional && &put == expected && body.len() == 8192);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            drop(stream);
            let (get, _, _, mut stream) = request(&l);
            assert_eq!(get.strip_prefix("GET "), put.strip_prefix("PUT "));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8192\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    let id = MemberIdentity { pool: [7; 16], member: [8; 16] };
    let dataset = DatasetId([4; 16]);
    let member = d.path().join("member");
    let data: Vec<u8> = (1..=PACKS)
        .flat_map(|i| std::iter::repeat_n(i as u8, CHUNK as usize))
        .collect();
    let mut pool = LocalPool::create_new(&member, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    pool.create_volume(dataset, (data.len() as u64).next_multiple_of(4096)).unwrap();
    pool.write_volume(dataset, 0, &data).unwrap();
    drop(pool);
    let v = Arc::new(Mutex::new(AttachedVolume::open(&member, id, dataset, 0).unwrap()));
    let local = d.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&local).unwrap();
    let w = PackWorker::start_mirrored(
        &v,
        Arc::new(PackDirectory::open(&local).unwrap()),
        PackTarget::from_bytes(8192).unwrap(),
        true,
        Some(Arc::new(S3Mirror::new(&format!("http://{addr}/bucket"), "us-east-1", &cred).unwrap())),
    ).unwrap();
    let st = wait(&w, |p| p.installed && p.remote_retry_pending == PACKS);
    assert_eq!(st.sealed_packs, PACKS as u64);
    assert_eq!(st.remote_failures, PACKS as u64);
    assert_eq!(st.remote_retry_pending, PACKS);
    assert_eq!(v.lock().unwrap().mapped_pack_frames(), PACKS);
    assert_eq!(fs::read_dir(local).unwrap().count(), PACKS);
    assert_eq!(AttachedVolume::read_shared(&v, 0, data.len()).unwrap(), data);
    v.lock().unwrap().flush().unwrap();
    let st = wait(&w, |p| p.remote_verified_bytes == PACKS as u64 * 8192);
    assert_eq!(st.remote_retries, PACKS as u64);
    assert_eq!(st.remote_retry_pending, 0);
    w.finish().unwrap();
    proxy.join().unwrap();
    drop(v);
    let mut reopened = AttachedVolume::open(&member, id, dataset, 0).unwrap();
    assert_eq!(reopened.read(0, data.len()).unwrap(), data);
}

#[test]
#[ignore = "requires /usr/bin/curl with SigV4 and a local TCP listener"]
fn changed_root_with_a_retry_in_flight_discards_old_work() {
    let d = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let cred = d.path().join("netrc");
    netrc(&cred, &key(), &key());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (here, waiting) = std::sync::mpsc::sync_channel(0);
    let proxy = thread::spawn(move || {
        let mut old = Vec::new();
        for i in 0..5 {
            let (put, conditional, mut body, mut s) = request(&l);
            assert!(conditional && put.starts_with("PUT /bucket/") && body.len() == 12288);
            match i {
                0 | 1 => old.push(put.clone()),
                2 => assert_eq!(put, old[0], "retry must retain the immutable key"),
                _ => assert!(!old.contains(&put), "retried a superseded root"),
            };
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            drop(s);
            let (get, _, _, mut s) = request(&l);
            assert_eq!(get.strip_prefix("GET "), put.strip_prefix("PUT "));
            if i == 2 {
                here.send(()).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
                let mut byte = [0];
                assert_eq!(s.read(&mut byte).unwrap(), 0, "obsolete curl did not close the socket");
                continue;
            }
            if i < 2 {
                body[64] ^= 1
            }
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            s.write_all(&body).unwrap();
        }
    });
    let local = d.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&local).unwrap();
    let v = volume(&d.path().join("member"));
    let w = PackWorker::start_mirrored(
        &v,
        Arc::new(PackDirectory::open(&local).unwrap()),
        PackTarget::from_bytes(12288).unwrap(),
        true,
        Some(Arc::new(
            S3Mirror::new(&format!("http://{addr}/bucket"), "us-east-1", &cred).unwrap(),
        )),
    )
    .unwrap();
    waiting.recv_timeout(Duration::from_secs(8)).unwrap();
    let old = v.lock().unwrap().flush().unwrap();
    v.lock().unwrap().write(0, &[0x38; 12288]).unwrap();
    let updated = v.lock().unwrap().flush().unwrap();
    assert_ne!(old, updated);
    assert_eq!(v.lock().unwrap().read(0, 12288).unwrap(), [0x38; 12288]);
    let st = wait(&w, |p| {
        p.remote_verified_bytes == 24576 && p.retired_packs == 2
    });
    proxy.join().unwrap();
    assert_eq!(
        (st.sealed_packs, st.remote_retries, st.remote_failures),
        (4, 1, 2)
    );
    assert_eq!(fs::read_dir(local).unwrap().count(), 2);
    assert_eq!(v.lock().unwrap().flush().unwrap(), updated);
}

#[test]
#[ignore = "requires /usr/bin/curl with SigV4 and a local TCP listener"]
fn late_valid_range_does_not_mix_old_and_new_rows() {
    let d = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let cred = d.path().join("netrc");
    netrc(&cred, &key(), &key());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (here, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, gate) = std::sync::mpsc::sync_channel(0);
    let proxy = thread::spawn(move || {
        let mut packs = std::collections::BTreeMap::new();
        for _ in 0..2 {
            let (put, cond, body, mut s) = request(&l);
            assert!(cond);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            drop(s);
            let (get, _, _, mut s) = request(&l);
            assert_eq!(get.strip_prefix("GET "), put.strip_prefix("PUT "));
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            s.write_all(&body).unwrap();
            packs.insert(get, body);
        }
        let (get, _, _, mut stream) = request(&l);
        let body = &packs[&get];
        here.send(()).unwrap();
        gate.recv_timeout(Duration::from_secs(8)).unwrap();
        stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4096\r\nContent-Range: bytes 4096-8191/12288\r\nConnection: close\r\n\r\n").unwrap();
        stream.write_all(&body[4096..8192]).unwrap();
    });
    let path = d.path().join("packs");
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let member = d.path().join("member");
    let v = volume(&member);
    let w = PackWorker::start_mirrored(
        &v,
        Arc::new(PackDirectory::open(&path).unwrap()),
        PackTarget::from_bytes(12288).unwrap(),
        false,
        Some(Arc::new(
            S3Mirror::new(&format!("http://{addr}/bucket"), "us-east-1", &cred)
                .unwrap()
                .with_read_fallback(),
        )),
    )
    .unwrap();
    wait(&w, |p| p.installed);
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let packs: Vec<_> = fs::read_dir(path).unwrap().map(|p| p.unwrap().path()).collect();
    let image = fs::read(&member).unwrap();
    // Select the first committed data frame. Its full canonical bytes, not
    // just the repeated payload, must occur exactly once on the member.
    let first = packs.iter().map(|pack| fs::read(pack).unwrap()).find_map(|pack| {
        let f = &pack[FRAME_BYTES..2 * FRAME_BYTES];
        let ordinal = u64::from_le_bytes(f[40..48].try_into().unwrap());
        (ordinal == 0).then(|| f.to_vec())
    }).expect("pack holding ordinal zero");
    let mut positions = image.chunks_exact(FRAME_BYTES).enumerate()
        .filter_map(|(i, f)| (f == first).then_some((i * FRAME_BYTES + HEADER_BYTES) as u64));
    let at = positions.next().unwrap();
    assert!(positions.next().is_none());
    for p in packs {
        fs::remove_file(p).unwrap();
    }
    let media = fs::OpenOptions::new().write(true).open(member).unwrap();
    media.write_all_at(&[0x5b], at).unwrap();
    let pending = v.clone();
    let reader = thread::spawn(move || AttachedVolume::read_shared(&pending, 0, 8192).unwrap());
    waiting.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(AttachedVolume::read_shared(&v, 8192, 4096).unwrap(), [0x4a; 4096]);
    media.write_all_at(&[0x4a], at).unwrap();
    v.lock().unwrap().write(0, &[0x91; 8192]).unwrap();
    v.lock().unwrap().flush().unwrap();
    release.send(()).unwrap();
    assert_eq!(reader.join().unwrap(), [0x91; 8192]);
    proxy.join().unwrap();
    assert_eq!(v.lock().unwrap().remote_read_counts(), (0, 1));
}
