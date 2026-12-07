// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_local_member::{MemberReader, ReadOnlyVolume, RootExpectation};

#[test]
#[ignore = "isolated nested VM created by validation/pack-power/run.py --replayable"]
fn acknowledged_block_write() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_PACK_POWER").as_deref(),
        Ok("replayable")
    );
    let member = Path::new("/member/replayable");
    let snapshot = [11; 16];
    let old = [0x5a; 4096];
    let new = [0xa7; 4096];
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
        assert_eq!(recovered.read(0, new.len()).unwrap(), new);
        drop(recovered);
        let (server, dev, _) = attach(member, expected.generation.get());
        dev.read_exact_at(&mut output, 0).unwrap();
        assert_eq!(output, new);
        assert_eq!(dev.write_at(&old, 4096).unwrap(), old.len());
        dev.sync_all().unwrap();
        drop(dev);
        stop_export(server);
        println!(
            "COLD-CHECKED replayable generation={} digest={digest}",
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
    let (_server, dev, sys) = attach(member, before.generation.get());
    assert_eq!(
        fs::read_to_string(sys.join("queue/write_cache"))
            .unwrap()
            .trim(),
        "write through"
    );
    let counter = flushes(&sys);
    assert_eq!(dev.write_at(&new, 0).unwrap(), new.len());
    dev.sync_all().unwrap();
    assert_eq!(flushes(&sys), counter);
    dev.read_exact_at(&mut output, 0).unwrap();
    assert_eq!(output, new);
    // Extract the expected descriptor hash without acquiring a second owner.
    // The test will fail if the write used the preexisting descriptor pairs.
    let raw = File::open(member).unwrap();
    let mut sector = [0; 4096];
    for off in [
        4096,
        8192,
        8388608 - LABEL_AREA_BYTES + 4096,
        8388608 - LABEL_AREA_BYTES + 8192,
    ] {
        raw.read_exact_at(&mut sector, off).unwrap();
        assert_eq!(sector, [0; 4096]);
    }
    let generation = before.generation.get() + 2; // takeover then one write
    raw.read_exact_at(&mut sector, (3 + generation % 4) * 4096)
        .unwrap();
    assert_eq!(
        u64::from_le_bytes(sector[56..64].try_into().unwrap()),
        generation
    );
    sector[328..4064].fill(0); // recover the exact ordinary descriptor body
    println!(
        "POWER-CUT replayable {}",
        blake3::hash(&sector[..4064]).to_hex()
    );
    // Do not close the client or server: wait for the runner to kill the VM.
    loop {
        thread::park();
    }
}
