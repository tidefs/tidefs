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
struct Fixture {
    _dir: tempfile::TempDir,
    member: PathBuf,
    tier: PathBuf,
    sock: PathBuf,
    size: u64,
}
impl Fixture {
    fn new(arena: u64) -> (Self, serde_json::Value) {
        Self::with_slots(arena, None)
    }
    fn with_slots(arena: u64, slots: Option<u8>) -> (Self, serde_json::Value) {
        Self::with_slots_and_capacity(arena, slots, 20480)
    }
    fn with_slots_and_capacity(
        arena: u64,
        slots: Option<u8>,
        capacity: u64,
    ) -> (Self, serde_json::Value) {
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
        let this = Self {
            _dir: tmp,
            member,
            tier,
            sock,
            size: 2 * LABEL_AREA_BYTES + arena * 4096,
        };
        let volume = this.provision_capacity(slots, capacity);
        (this, volume)
    }
    fn provision(&self) -> serde_json::Value {
        self.provision_with_slots(None)
    }
    fn provision_with_slots(&self, slots: Option<u8>) -> serde_json::Value {
        self.provision_capacity(slots, 20480)
    }
    fn provision_capacity(&self, slots: Option<u8>, capacity: u64) -> serde_json::Value {
        let member = &self.member;
        let tier = &self.tier;
        let size = self.size;
        let pool = "07".repeat(16);
        let mem = "08".repeat(16);
        let target = format!("{}/{}", pool, "04".repeat(16));
        let size_text = size.to_string();
        let mut args = vec![
            "pool",
            "create",
            &pool,
            "--file-devices",
            "--canonical-member",
            &mem,
            "--member-bytes",
            &size_text,
            "--devices",
            member.to_str().unwrap(),
            "--json",
        ];
        let count = slots.unwrap_or(1).to_string();
        if slots.is_some() {
            args.extend(["--external-pack-slots", &count]);
        } else {
            args.push("--external-volume");
        }
        let created = cli(&args);
        assert_eq!(
            created["format"],
            if slots.is_some() {
                "canonical-member-pack-bank"
            } else {
                "canonical-member-external-pack"
            }
        );
        let capacity = capacity.to_string();
        let args = [
            "volume",
            "create",
            &target,
            "--size",
            &capacity,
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
        cli(&args)
    }
    fn attach(&self, generation: u64, digest: &str) -> (Server, File, File) {
        self.attach_with(generation, digest, |_| {})
    }
    fn command(&self, generation: u64, digest: &str) -> Command {
        let mut serve = export_command(&self.member, VOL, generation, None);
        serve
            .arg("--expected-root-digest")
            .arg(digest)
            .arg("--authoritative-pack-dir")
            .arg(&self.tier)
            .arg("--job-socket")
            .arg(&self.sock);
        serve
    }
    fn attach_with(
        &self,
        generation: u64,
        digest: &str,
        configure: impl FnOnce(&mut Command),
    ) -> (Server, File, File) {
        let mut serve = self.command(generation, digest);
        configure(&mut serve);
        let (srv, dev, _) = wait_for_device(Server(serve.spawn().unwrap()), true);
        let direct = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
            .unwrap();
        (srv, dev, direct)
    }
    fn job(&self, name: &str, tok: Option<&str>) -> serde_json::Value {
        self.job_with_frames(name, tok, None)
    }
    fn job_with_frames(
        &self,
        name: &str,
        tok: Option<&str>,
        frames: Option<u8>,
    ) -> serde_json::Value {
        let path = self.sock.to_str().unwrap();
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            cmd.args(["block", "reclaim", name, "--json", "--socket", path]);
            if let Some(n) = frames {
                cmd.arg("--pack-frames").arg(n.to_string());
            }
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
    }
    fn wait(&self, want: &str) -> serde_json::Value {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let s = self.job("status", None);
            if s["state"] == want {
                break s;
            }
            assert!(Instant::now() < end, "{s}");
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn snap(&self, name: &str, token: &str, g: u64) {
        cli(&[
            "block",
            "snapshot",
            name,
            "--expected-generation",
            &g.to_string(),
            "--instance",
            token,
            "--socket",
            self.sock.to_str().unwrap(),
            "--json",
        ]);
    }
}
fn run(writes: u8, cut: bool) {
    let (f, vol) = Fixture::new(48);
    let size = f.size;
    let member = f.member.as_path();
    let tier = f.tier.as_path();
    let obj = tier.join("tidefs-authority-1.tpack");
    let t = f._dir.path();
    let (srv, dev, direct) = f.attach(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
    );
    let job = |name: &str, tok: Option<&str>| f.job(name, tok);
    let wait = |want: &str| f.wait(want);
    direct.write_all_at(&Page([0x35; 4096]).0, 8192).unwrap();
    let observed = job("status", None);
    let token = observed["instance"].as_str().unwrap();
    f.snap(
        &"05".repeat(16),
        token,
        observed["generation"].as_u64().unwrap(),
    );
    job("pause", Some(token));
    job("compact-one", Some(token));
    direct.write_all_at(&Page([0x96; 4096]).0, 8192).unwrap();
    let g = job("status", None)["generation"].as_u64().unwrap();
    job("resume", Some(token));
    assert_eq!(wait("blocked")["generation"], g);
    assert!(!obj.exists());
    let prior = fs::read(member).unwrap();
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
    assert_eq!(&fs::read(member).unwrap()[src..src + 4096], &sealed[4096..]);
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
    let after = fs::read(member).unwrap();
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
    let missing = MemberReader::open_with_authoritative_pack(member, ID, tier);
    assert!(missing.is_err());
    let root = {
        let latest = ((tip % 2 + 1) * 4096) as usize;
        blake3::Hash::from_bytes(after[latest + 4064..latest + 4096].try_into().unwrap()).to_hex()
    };
    let mut deny = export_command(member, VOL, tip, None);
    deny.arg("--authoritative-pack-dir")
        .arg(tier)
        .arg("--expected-root-digest")
        .arg(root.as_str());
    expect_refused(deny, "No such file");
    assert!(fs::read(member).unwrap() == after);
    fs::rename(held, &obj).unwrap();
    let r = MemberReader::open_with_authoritative_pack(member, ID, tier).unwrap();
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

#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn recycle_returns_physical_blocks_and_stops_at_snapshot() {
    use std::os::unix::fs::MetadataExt;
    // Leave metadata room throughout so no refusal can be explained by ENOSPC.
    let (f, vol) = Fixture::new(192);
    let (mut srv, dev, direct) = f.attach(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
    );
    let obj = f.tier.join("tidefs-authority-1.tpack");
    let status = f.job("status", None);
    let token = status["instance"].as_str().unwrap();
    let job = |op, want| {
        f.job(op, Some(token));
        f.wait(want)["generation"].as_u64().unwrap()
    };
    let write = |v| direct.write_all_at(&Page([v; 4096]).0, 0).unwrap();
    let read = |v| {
        let mut p = Page([0; 4096]);
        direct.read_exact_at(&mut p.0, 0).unwrap();
        assert_eq!(p.0, [v; 4096]);
    };
    write(1);
    let mut g = job("recycle-one", "complete");
    let mut returned = 0;
    for i in 1..=9u8 {
        let old = File::open(&obj).unwrap();
        let orig = fs::read(&obj).unwrap();
        let ino = old.metadata().unwrap().ino();
        write(i + 1);
        assert_eq!(job("recycle-one", "blocked"), g + 1);
        assert_eq!(fs::metadata(&obj).unwrap().ino(), ino); // predecessor
        write(i + 10);
        assert_eq!(job("compact-one", "blocked"), g + 2); // permanent mode never unlinks
        assert_eq!(job("recycle-one", "complete"), g + 3);
        g += 3;
        read(i + 10);
        assert_eq!(old.metadata().unwrap().nlink(), 0);
        assert_ne!(fs::metadata(&obj).unwrap().ino(), ino);
        assert_ne!(fs::read(&obj).unwrap(), orig);
        let mut held = [0; 8192];
        old.read_exact_at(&mut held, 0).unwrap();
        assert_eq!(&held[..], orig);
        let dir = File::open(&f.tier).unwrap();
        let free = || {
            rustix::fs::syncfs(&dir).unwrap();
            rustix::fs::fstatvfs(&dir).unwrap().f_bfree
        };
        let before = free();
        drop(old);
        let after = free();
        assert!(
            after > before,
            "ext4 blocks held {before}, after close {after}"
        );
        returned += after - before;
        assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 1);
    }
    let pin = fs::metadata(&obj).unwrap().ino();
    let snap = "ab".repeat(16);
    f.snap(&snap, token, g);
    write(0x99);
    write(0x98);
    assert_eq!(job("recycle-one", "blocked"), g + 3);
    assert_eq!(fs::metadata(&obj).unwrap().ino(), pin);
    read(0x98);
    srv.0.kill().unwrap();
    assert_eq!(srv.0.wait().unwrap().signal(), Some(9));
    drop(direct);
    drop(dev);
    let r = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
    let v = r.recover_pool(g + 3).unwrap();
    let mut expected = vec![0; 20480];
    expected[..4096].fill(0x98);
    assert!(v.read_volume(VOL, 0, 20480).unwrap() == expected);
    expected[..4096].fill(19);
    assert!(v.read_volume_snapshot(VOL, [0xab; 16], 0, 20480).unwrap() == expected);
    assert_eq!(fs::metadata(&f.member).unwrap().len(), f.size);
    eprintln!("9 live pack replacements; {returned} ext4 blocks returned after last old fd closes; predecessor and snapshot refused retirement; cold SIGKILL images exact at {}",g+3);
}
#[test]
#[ignore = "requires isolated Linux ublk and private ext4 TMPDIR with fs-verity"]
fn neither_a_permanent_pack_nor_an_inherited_recyclable_pack_can_be_unlinked() {
    use std::os::unix::fs::MetadataExt;
    for mode in ["compact-one", "recycle-one"] {
        let (f, vol) = Fixture::new(64);
        let (srv, dev, direct) = f.attach(
            vol["generation"].as_u64().unwrap(),
            vol["root_digest"].as_str().unwrap(),
        );
        let obj = f.tier.join("tidefs-authority-1.tpack");
        let status = f.job("status", None);
        let token = status["instance"].as_str().unwrap();
        direct.write_all_at(&Page([1; 4096]).0, 0).unwrap();
        f.job(mode, Some(token));
        let published = f.wait("complete")["generation"].as_u64().unwrap();
        let ino = fs::metadata(&obj).unwrap().ino();
        let orig = fs::read(&obj).unwrap();
        direct.write_all_at(&Page([2; 4096]).0, 0).unwrap();
        direct.write_all_at(&Page([3; 4096]).0, 0).unwrap();
        if mode == "compact-one" {
            f.job("recycle-one", Some(token));
            assert_eq!(f.wait("blocked")["generation"], published + 2);
        }
        drop(direct);
        drop(dev);
        stop_export(srv);
        let stamp = {
            let r = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
            r.recover_pool(published + 2).unwrap().stamp()
        };
        let (srv, dev, direct) = f.attach(
            stamp.generation.get(),
            blake3::Hash::from_bytes(stamp.digest).to_hex().as_str(),
        );
        let now = f.job("status", None);
        assert_ne!(now["instance"], token);
        f.job("recycle-one", now["instance"].as_str());
        assert_eq!(f.wait("blocked")["generation"], now["generation"]);
        assert_eq!(fs::metadata(&obj).unwrap().ino(), ino);
        assert_eq!(fs::read(&obj).unwrap(), orig);
        drop(direct);
        drop(dev);
        stop_export(srv);
    }
}

#[test]
#[ignore = "requires isolated Linux ublk, prlimit and private ext4 TMPDIR with fs-verity"]
fn partial_anonymous_write_leaves_no_name_or_member_edit() {
    let (f, vol) = Fixture::new(64);
    let (mut srv, dev, direct) = f.attach(
        vol["generation"].as_u64().unwrap(),
        vol["root_digest"].as_str().unwrap(),
    );
    direct.write_all_at(&Page([0x35; 4096]).0, 0).unwrap();
    let st = f.job("status", None);
    let token = st["instance"].as_str().unwrap();
    let g = st["generation"].as_u64().unwrap();
    let prior = fs::read(&f.member).unwrap();
    // The first pack pwrite at 4096 can only write 904 of 4096 bytes.
    // A real SIGXFSZ on the next pwrite kills the writer; no failpoint.
    assert!(Command::new("prlimit")
        .args(["--pid", &srv.0.id().to_string(), "--fsize=5000:5000"])
        .status()
        .unwrap()
        .success());
    let _ = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "block",
            "reclaim",
            "compact-one",
            "--instance",
            token,
            "--socket",
        ])
        .arg(&f.sock)
        .output()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(s) = srv.0.try_wait().unwrap() {
            assert_eq!(s.signal(), Some(libc::SIGXFSZ));
            break;
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(10));
    }
    drop(direct);
    drop(dev);
    assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 0);
    assert!(fs::read(&f.member).unwrap() == prior);
    // A foreign/incomplete stage is not an excuse to truncate it or publish.
    let stage = f.tier.join(".tidefs-authority-stage");
    fs::write(&stage, b"foreign stage").unwrap();
    let at = ((g % 2 + 1) * 4096 + 4064) as usize;
    let digest = blake3::Hash::from_bytes(prior[at..at + 32].try_into().unwrap());
    let mut f = f;
    f.sock = f._dir.path().join("cold.sock");
    let (srv, dev, direct) = f.attach(g, digest.to_hex().as_str());
    let now = f.job("status", None);
    f.job("compact-one", now["instance"].as_str());
    assert_eq!(f.wait("failed")["generation"], g + 1);
    assert_eq!(fs::read(stage).unwrap(), b"foreign stage");
    assert!(!f.tier.join("tidefs-authority-1.tpack").exists());
    let mut page = Page([0; 4096]);
    direct.read_exact_at(&mut page.0, 0).unwrap();
    assert_eq!(page.0, [0x35; 4096]);
    drop(direct);
    drop(dev);
    stop_export(srv);
}

#[path = "authority_power.rs"]
mod power;

#[path = "authority_bank.rs"]
mod bank;

#[path = "job_start.rs"]
mod job_start;
