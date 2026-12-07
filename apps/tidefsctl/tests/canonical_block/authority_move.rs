// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::os::{
    fd::AsRawFd,
    unix::fs::{OpenOptionsExt, PermissionsExt},
};
use tidefs_local_member::MemberReader;
fn cli(args: &[&str]) -> serde_json::Value {
    let r = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(args)
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    serde_json::from_slice(&r.stdout).unwrap()
}
#[repr(align(4096))]
struct Page([u8; 4096]);
#[test]
#[ignore = "requires isolated Linux ublk and private TMPDIR with fs-verity"]
fn publish_then_reuse_the_exact_source_on_one_open_device() {
    run(64, false)
}
#[test]
#[ignore = "requires isolated Linux ublk and private TMPDIR with fs-verity"]
fn backend_loss_after_pack_publication_requires_pack_even_before_member_reuse() {
    run(0, true)
}
#[test]
#[ignore = "requires isolated Linux ublk and private TMPDIR with fs-verity"]
fn backend_loss_after_source_slot_reuse_recovers_pack_and_snapshot() {
    run(64, true)
}
fn run(writes: u8, cut: bool) {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    fs::set_permissions(t, fs::Permissions::from_mode(0o700)).unwrap();
    let member = t.join("member");
    let tier = t.join("pack");
    fs::create_dir(&tier).unwrap();
    fs::set_permissions(&tier, fs::Permissions::from_mode(0o700)).unwrap();
    let sock = t.join("job.sock");
    let obj = tier.join("tidefs-authority-1.tpack");
    let pool = "07".repeat(16);
    let mem = "08".repeat(16);
    let target = format!("{}/{}", pool, "04".repeat(16));
    let size = 2 * LABEL_AREA_BYTES + 48 * 4096;
    let created = cli(&[
        "pool",
        "create",
        &pool,
        "--file-devices",
        "--canonical-member",
        &mem,
        "--external-volume",
        "--member-bytes",
        &size.to_string(),
        "--devices",
        member.to_str().unwrap(),
        "--json",
    ]);
    let args = [
        "volume",
        "create",
        &target,
        "--size",
        "20480",
        "--canonical-member",
        &mem,
        "--devices",
        member.to_str().unwrap(),
        "--authoritative-pack-dir",
        tier.to_str().unwrap(),
        "--expected-root-digest",
        created["root_digest"].as_str().unwrap(),
        "--json",
    ];
    let volume = cli(&args);
    let mut serve = export_command(&member, VOL, volume["generation"].as_u64().unwrap(), None);
    serve
        .arg("--expected-root-digest")
        .arg(volume["root_digest"].as_str().unwrap())
        .arg("--authoritative-pack-dir")
        .arg(&tier)
        .arg("--job-socket")
        .arg(&sock);
    let (srv, dev, _) = wait_for_device(Server(serve.spawn().unwrap()), true);
    let direct = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap();
    let path = sock.to_str().unwrap();
    let job = |name: &str, tok: Option<&str>| {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            cmd.args(["block", "reclaim", name, "--json", "--socket", path]);
            if let Some(token) = tok {
                cmd.args(["--instance", token]);
            }
            let r = cmd.output().unwrap();
            if r.status.success() {
                break serde_json::from_slice::<serde_json::Value>(&r.stdout).unwrap();
            }
            let e = String::from_utf8_lossy(&r.stderr);
            assert!(
                e.contains("live writer busy") && Instant::now() < end,
                "{e}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    direct.write_all_at(&Page([0x35; 4096]).0, 8192).unwrap();
    let observed = job("status", None);
    let token = observed["instance"].as_str().unwrap();
    cli(&[
        "block",
        "snapshot",
        &"05".repeat(16),
        "--expected-generation",
        &observed["generation"].as_u64().unwrap().to_string(),
        "--instance",
        token,
        "--socket",
        path,
        "--json",
    ]);
    job("pause", Some(token));
    job("compact-one", Some(token));
    direct.write_all_at(&Page([0x96; 4096]).0, 8192).unwrap();
    let g = job("status", None)["generation"].as_u64().unwrap();
    let wait = |want: &str| {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let s = job("status", None);
            if s["state"] == want {
                break s;
            }
            assert!(Instant::now() < end, "{s}");
            thread::sleep(Duration::from_millis(5));
        }
    };
    job("resume", Some(token));
    assert_eq!(wait("blocked")["generation"], g);
    assert!(!obj.exists());
    let prior = fs::read(&member).unwrap();
    job("compact-one", Some(token));
    assert_eq!(wait("complete")["generation"], g + 1);
    let sealed = fs::read(&obj).unwrap();
    assert_eq!(sealed.len(), 8192);
    let offsets: Vec<_> = prior
        .chunks_exact(4096)
        .enumerate()
        .filter(|(_, bytes)| *bytes == &sealed[4096..])
        .map(|(i, _)| i * 4096)
        .collect();
    assert_eq!(offsets.len(), 1);
    let src = offsets[0];
    assert_eq!(
        &fs::read(&member).unwrap()[src..src + 4096],
        &sealed[4096..]
    );
    let mut seen = Page([0; 4096]);
    let mut refusals = 0;
    for value in 1..=writes {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            match direct.write_at(&Page([value; 4096]).0, 0) {
                Ok(4096) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) && Instant::now() < until => {
                    refusals += 1;
                    direct.read_exact_at(&mut seen.0, 0).unwrap();
                    assert_eq!(seen.0, [value - 1; 4096]);
                    thread::sleep(Duration::from_millis(15));
                }
                r => panic!("churn {value}: {r:?}"),
            }
        }
        direct.read_exact_at(&mut seen.0, 8192).unwrap();
        assert_eq!(seen.0, [0x96; 4096]);
    }
    if !cut {
        direct.sync_all().unwrap();
    }
    if writes != 0 {
        assert!(refusals > 0);
    }
    let tip = job("status", None)["generation"].as_u64().unwrap();
    assert_eq!(tip, g + 1 + u64::from(writes));
    let after = fs::read(&member).unwrap();
    assert_eq!(after.len(), size as usize);
    if writes > 0 {
        assert_ne!(&after[src..src + 4096], &sealed[4096..]);
        assert!(!after.chunks_exact(4096).any(|s| s == &sealed[4096..]));
    } else {
        assert_eq!(&after[src..src + 4096], &sealed[4096..]);
    }
    assert!(fs::read(&obj).unwrap() == sealed);
    if cut {
        let mut srv = srv;
        srv.0.kill().unwrap();
        assert_eq!(srv.0.wait().unwrap().signal(), Some(9));
        drop(direct);
        drop(dev);
    } else {
        drop(direct);
        drop(dev);
        stop_export(srv);
    }
    // Withhold only the pack name after the worker is gone. In the first
    // kill case the old bytes are still present at exactly the old address.
    let held = t.join("withheld");
    fs::rename(&obj, &held).unwrap();
    let missing = MemberReader::open_with_authoritative_pack(&member, ID, &tier);
    assert!(missing.is_err());
    let root = {
        let latest = ((tip % 2 + 1) * 4096) as usize;
        blake3::Hash::from_bytes(after[latest + 4064..latest + 4096].try_into().unwrap()).to_hex()
    };
    let mut deny = export_command(&member, VOL, tip, None);
    deny.arg("--authoritative-pack-dir")
        .arg(&tier)
        .arg("--expected-root-digest")
        .arg(root.as_str());
    expect_refused(deny, "No such file");
    assert!(fs::read(&member).unwrap() == after);
    fs::rename(held, &obj).unwrap();
    let r = MemberReader::open_with_authoritative_pack(&member, ID, &tier).unwrap();
    let v = r.recover_pool(tip).unwrap();
    let mut image = vec![0; 20480];
    image[..4096].fill(writes);
    image[8192..12288].fill(0x96);
    assert!(v.read_volume(VOL, 0, image.len()).unwrap() == image);
    image[..4096].fill(0);
    image[8192..12288].fill(0x35);
    assert!(
        v.read_volume_snapshot(VOL, [5; 16], 0, image.len())
            .unwrap()
            == image
    );
    eprintln!("published generation {}; verified predecessor slot {src}, {writes} overwrites on one FD, {refusals} space refusals; SIGKILL={cut}, recovered live and snapshot at {tip}",g+1);
}
