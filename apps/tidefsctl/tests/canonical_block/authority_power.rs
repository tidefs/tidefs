// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Run only inside the private two-disk guest from validation/pack-power.
use super::*;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
const FINAL: &str = "tidefs-authority-1.tpack";
const STAGE: &str = ".tidefs-authority-stage";
fn console(s: &str) {
    writeln!(
        OpenOptions::new().write(true).open("/dev/console").unwrap(),
        "{s}"
    )
    .unwrap();
}
fn root(f: &Fixture, g: u64) -> String {
    let mut digest = [0; 32];
    File::open(&f.member)
        .unwrap()
        .read_exact_at(&mut digest, (g % 2 + 1) * 4096 + 4064)
        .unwrap();
    blake3::Hash::from_bytes(digest).to_hex().to_string()
}
#[test]
#[ignore = "requires a freshly booted isolated VM with two dedicated ext4 scratch disks"]
fn two_disk_power() {
    let point = std::env::var("TIDEFS_TEST_PACK_POWER")
        .expect("run validation/pack-power in its isolated VM");
    let transition = point.strip_prefix("group-").unwrap_or(&point);
    let grouped = transition != point;
    assert!(matches!(transition, "prepared" | "renamed" | "published"));
    let target = grouped.then_some(2);
    let final_name = if grouped {
        "tidefs-bank-0.tpack"
    } else {
        FINAL
    };
    let stage_name = if grouped {
        ".tidefs-bank-stage-0"
    } else {
        STAGE
    };
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("job.sock");
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let f = Fixture {
        _dir: tmp,
        member: "/member/data".into(),
        tier: "/tier/packs".into(),
        sock,
        size: 2 * LABEL_AREA_BYTES + 96 * 4096,
    };
    assert_ne!(
        fs::metadata("/member").unwrap().dev(),
        fs::metadata("/tier").unwrap().dev()
    );
    let cold = std::env::var("TIDEFS_TEST_POWER_DIGEST").ok();
    if let Some(digest) = cold {
        let published = transition == "published";
        let g = if published { 8 } else { 7 };
        assert_eq!(root(&f, g), digest);
        let named = f.tier.join(final_name);
        let stage = f.tier.join(stage_name);
        assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 1);
        if transition == "prepared" {
            assert!(stage.exists() && !named.exists());
        } else if published {
            assert!(named.exists() && !stage.exists());
        }
        let original = if named.exists() {
            named.clone()
        } else {
            stage.clone()
        };
        let ino = fs::metadata(&original).unwrap().ino();
        let bytes = fs::read(&original).unwrap();
        assert_eq!(bytes.len(), if grouped { 12288 } else { 8192 });
        assert_eq!(&bytes[..8], b"TIDEPK01");
        let (srv, dev, direct) = f.attach(g, &digest);
        let mut page = Page([0; 4096]);
        direct.read_exact_at(&mut page.0, 0).unwrap();
        assert_eq!(page.0, [0x98; 4096]);
        let st = f.job("status", None);
        let token = st["instance"].as_str().unwrap();
        let mut end = g + 1;
        if !published {
            f.job_with_frames("recycle-one", Some(token), target);
            assert_eq!(f.wait("complete")["generation"], g + 2);
            end += 1;
        }
        assert_eq!(fs::metadata(&named).unwrap().ino(), ino);
        assert_eq!(fs::read(&named).unwrap(), bytes);
        assert!(!stage.exists());
        if grouped {
            f.job_with_frames("recycle-one", Some(token), target);
            end += 1;
            assert_eq!(f.wait("complete")["generation"], end);
            assert_eq!(fs::read_dir(&f.tier).unwrap().count(), 1);
            assert_eq!(fs::read(&named).unwrap(), bytes);
        }
        direct.write_all_at(&Page([0x61; 4096]).0, 0).unwrap();
        direct.write_all_at(&Page([0x62; 4096]).0, 0).unwrap();
        end += 2;
        f.job_with_frames("recycle-one", Some(token), target);
        if grouped {
            end += 1;
            assert_eq!(f.wait("complete")["generation"], end);
            assert!(f.tier.join("tidefs-bank-1.tpack").exists());
        } else {
            assert_eq!(f.wait("blocked")["generation"], end);
        }
        assert_eq!(fs::metadata(&named).unwrap().ino(), ino);
        drop(direct);
        drop(dev);
        stop_export(srv);
        let reader = MemberReader::open_with_authoritative_pack(&f.member, ID, &f.tier).unwrap();
        let v = reader.recover_pool(end).unwrap();
        let mut image = vec![0; 20480];
        image[..4096].fill(0x62);
        assert!(v.read_volume(VOL, 0, image.len()).unwrap() == image);
        image[..4096].fill(0x35);
        assert!(
            v.read_volume_snapshot(VOL, [0xab; 16], 0, image.len())
                .unwrap()
                == image
        );
        console(&format!(
            "COLD-CHECKED {point} generation={g} inode={ino} final={end}"
        ));
    } else {
        fs::create_dir(&f.tier).unwrap();
        fs::set_permissions(&f.tier, fs::Permissions::from_mode(0o700)).unwrap();
        let vol = if grouped {
            f.provision_with_slots(Some(2))
        } else {
            f.provision()
        };
        let (_srv, _dev, direct) = f.attach(
            vol["generation"].as_u64().unwrap(),
            vol["root_digest"].as_str().unwrap(),
        );
        direct.write_all_at(&Page([0x35; 4096]).0, 0).unwrap();
        let st = f.job("status", None);
        let token = st["instance"].as_str().unwrap();
        f.snap(&"ab".repeat(16), token, st["generation"].as_u64().unwrap());
        direct.write_all_at(&Page([0x98; 4096]).0, 0).unwrap();
        assert_eq!(f.job("status", None)["generation"], 7);
        // Persist fixture names before inducing the product transition. No
        // fixture sync after dispatch; the cold test depends on product barriers.
        for path in [Path::new("/member"), Path::new("/tier")] {
            File::open(path).unwrap().sync_all().unwrap();
        }
        let _gate = if transition != "published" {
            let c = Command::new("/gate")
                .arg(&f.tier)
                .arg(transition)
                .arg(if transition == "prepared" {
                    stage_name
                } else {
                    final_name
                })
                .spawn()
                .unwrap();
            wait_file("/run/gate-ready");
            Some(c)
        } else {
            None
        };
        f.job_with_frames("recycle-one", Some(token), target);
        let g = if transition == "published" {
            assert_eq!(f.wait("complete")["generation"], 8);
            8
        } else {
            wait_file("/run/gate-hit");
            7
        };
        console(&format!("POWER-CUT {point} {}", root(&f, g)));
        loop {
            thread::park()
        }
    }
}
fn wait_file(path: &str) {
    let end = Instant::now() + Duration::from_secs(8);
    while !Path::new(path).exists() {
        assert!(Instant::now() < end, "timeout: {path}");
        thread::sleep(Duration::from_millis(10));
    }
}
