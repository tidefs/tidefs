// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{os::fd::AsRawFd, os::unix::fs::OpenOptionsExt};

#[repr(align(4096))]
struct Page([u8; 4096]);

fn direct(dev: &File) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
        .unwrap()
}
use tidefs_local_member::{MemberReader, ReadOnlyVolume, RootExpectation};

#[test]
#[ignore = "isolated nested VM created by validation/pack-power/run.py --replayable"]
fn acknowledged_block_write() {
    let point = std::env::var("TIDEFS_TEST_PACK_POWER").unwrap();
    assert!(matches!(
        point.as_str(),
        "replayable" | "replayable-before" | "replayable-partial"
    ));
    let preack = point != "replayable";
    let member = Path::new("/member/replayable");
    let snapshot = [11; 16];
    let old = [0x5a; 4096];
    let new = [0xa7; 4096];
    let want = if preack { old } else { new };
    let mut output = [0; 4096];
    if let Ok(digest) = std::env::var("TIDEFS_TEST_POWER_DIGEST") {
        let reader = MemberReader::open(member, ID).unwrap();
        let view = reader.recover_pool(0).unwrap();
        assert_eq!(
            blake3::Hash::from_bytes(view.stamp().digest)
                .to_hex()
                .as_str(),
            digest
        );
        assert_eq!(
            view.read_volume_snapshot(VOL, snapshot, 0, old.len())
                .unwrap(),
            old
        );
        let expected = view.stamp();
        drop(view);
        drop(reader);
        let recovered = ReadOnlyVolume::open(
            member,
            ID,
            VOL,
            RootExpectation {
                minimum_generation: expected.generation.get(),
                expected_digest: Some(expected.digest),
            },
        )
        .unwrap();
        assert_eq!(recovered.read(0, want.len()).unwrap(), want);
        drop(recovered);
        let (server, dev, _) = attach(member, expected.generation.get());
        dev.read_exact_at(&mut output, 0).unwrap();
        assert_eq!(output, want);
        assert_eq!(dev.write_at(&old, 4096).unwrap(), old.len());
        dev.sync_all().unwrap();
        drop(dev);
        stop_export(server);
        println!(
            "COLD-CHECKED {point} generation={} digest={digest}",
            expected.generation
        );
        return;
    }
    let mut create = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    let created = create
        .args([
            "pool",
            "create",
            &"07".repeat(16),
            "--devices",
            member.to_str().unwrap(),
            "--canonical-member",
            &"08".repeat(16),
            "--member-bytes",
            "8388608",
            "--file-devices",
            "--replayable",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(String::from_utf8_lossy(&created.stdout).contains("canonical-member-replayable"));
    let mut pool = LocalPool::import(member, ID, 0).unwrap();
    pool.create_volume(VOL, 65536).unwrap();
    let before = pool.write_volume(VOL, 0, &old).unwrap();
    drop(pool);
    let before =
        LocalPool::snapshot_volume_offline(member, ID, before.generation.get(), VOL, snapshot)
            .unwrap();
    const MEMBER_BYTES: u64 = 8388608;
    let generation = before.generation.get() + 2; // takeover then one write
    let rel = |g| (3 + 17 * (g % 4)) * 4096;
    let raw = File::open(member).unwrap();
    let exact = |generation| {
        let mut sector = [0; 4096];
        raw.read_exact_at(&mut sector, rel(generation)).unwrap();
        assert_eq!(
            u64::from_le_bytes(sector[56..64].try_into().unwrap()),
            generation
        );
        sector[328..4064].fill(0); // recover the exact ordinary descriptor body
        blake3::hash(&sector[..4064]).to_hex().to_string()
    };
    if preack {
        // Takeover itself has not happened yet. Its descriptor digest is
        // known after attach. The interposer receives that digest via a
        // guest-local file populated before submitting the real block write.
        let mut export = export_command(member, VOL, before.generation.get(), None);
        let (server, dev, _) = ublk::wait_for_export(Server(
            export
                .env("LD_PRELOAD", "/cut-before-seal.so")
                .env("TIDEFS_TEST_CUT_POINT", &point)
                .env(
                    "TIDEFS_TEST_CUT_SEAL",
                    (MEMBER_BYTES - LABEL_AREA_BYTES + rel(generation)).to_string(),
                )
                .spawn()
                .unwrap(),
        ));
        fs::write("/run/replayable-cut-prior", exact(generation - 1)).unwrap();
        // If the request returns, the cut missed the real publication.
        let result = direct(&dev).write_at(&Page(new).0, 0);
        drop(server);
        panic!("write unexpectedly completed before the cut: {result:?}");
    }
    let (_server, dev, sys) = attach(member, before.generation.get());
    assert_eq!(
        fs::read_to_string(sys.join("queue/write_cache"))
            .unwrap()
            .trim(),
        "write through"
    );
    let counter = flushes(&sys);
    let dev = direct(&dev);
    assert_eq!(dev.write_at(&Page(new).0, 0).unwrap(), new.len());
    dev.sync_all().unwrap();
    assert_eq!(flushes(&sys), counter);
    let mut page = Page([0; 4096]);
    dev.read_exact_at(&mut page.0, 0).unwrap();
    assert_eq!(page.0, new);
    // Extract the expected descriptor hash without acquiring a second owner.
    // The test will fail if the write used the preexisting descriptor pairs.
    let mut sector = [0; 4096];
    for off in [
        4096,
        8192,
        MEMBER_BYTES - LABEL_AREA_BYTES + 4096,
        MEMBER_BYTES - LABEL_AREA_BYTES + 8192,
    ] {
        raw.read_exact_at(&mut sector, off).unwrap();
        assert_eq!(sector, [0; 4096]);
    }
    println!("POWER-CUT {point} {}", exact(generation));
    // Do not close the client or server: wait for the runner to kill the VM.
    loop {
        thread::park();
    }
}
