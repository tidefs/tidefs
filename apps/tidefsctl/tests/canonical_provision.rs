// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const POOL: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MEMBER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn report(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn status_refusal(output: Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).expect("JSON status refusal");
    let error = value["error"].as_str().unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "ok": false,
            "command": "pool",
            "operation": "status",
            "pool_name": POOL,
            "pool_uuid": null,
            "source:status": "source:unsupported-or-offline",
            "error": error,
        })
    );
    error.to_owned()
}

fn repair_refusal(output: Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("expected a JSON repair refusal ({error}): {output:?}"));
    assert!(output.stderr.is_empty(), "{output:?}");
    let reason = report["error"].as_str().expect("repair refusal reason");
    assert_eq!(
        report,
        serde_json::json!({"ok": false, "command": "pool repair", "error": reason})
    );
    reason.to_owned()
}

fn metadata_leaf(kind: u16, count: u16, stride: u16) -> Vec<u8> {
    let mut bytes = vec![0; 24];
    bytes[..8].copy_from_slice(b"TIDELEAF");
    bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
    bytes[10..12].copy_from_slice(&kind.to_le_bytes());
    bytes[16..18].copy_from_slice(&count.to_le_bytes());
    bytes[18..20].copy_from_slice(&stride.to_le_bytes());
    bytes
}

fn allocator_suffix(start: u64, end: u64) -> Vec<u8> {
    let mut bytes = metadata_leaf(2, 1, 16);
    bytes.extend_from_slice(&start.to_le_bytes());
    bytes.extend_from_slice(&(end - start).to_le_bytes());
    bytes
}

fn append_volume_row(
    catalog: &mut Vec<u8>,
    volume: tidefs_canonical_frame::DatasetId,
    block: u64,
    chosen: tidefs_local_member::FramePlacement,
) {
    catalog.extend_from_slice(&2u64.to_le_bytes());
    catalog.extend_from_slice(&volume.0);
    catalog.extend_from_slice(&block.to_le_bytes());
    catalog.extend_from_slice(&chosen.offset.to_le_bytes());
    catalog.extend_from_slice(&chosen.allocation_generation.get().to_le_bytes());
    catalog.extend_from_slice(&chosen.frame.key.version.to_le_bytes());
    catalog.extend_from_slice(&chosen.frame.payload_len.to_le_bytes());
    catalog.extend_from_slice(&2u32.to_le_bytes());
    catalog.extend_from_slice(&chosen.frame.digest);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_create_preserves_outcome_when_json_stdout_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let create = ["pool", "create", POOL, "--devices", "member", "--file-devices",
        "--canonical-member", MEMBER, "--member-bytes", "4194304", "--json"];
    let run_full = |args: &[&str], code| {
        let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .current_dir(dir.path()).args(args).stdout(std::process::Stdio::from(full))
            .output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("failed to write JSON create report to stdout:") && stderr.contains("No space left on device"), "{stderr}");
        stderr
    };

    let mut invalid = create;
    invalid[9] = "16EiB";
    let stderr = run_full(&invalid, 2);
    assert!(stderr.contains("invalid --member-bytes: byte size overflows u64"), "{stderr}");
    assert!(!path.exists());

    let stderr = run_full(&create, 1);
    let status = report(cli(dir.path(), &["pool", "status", POOL, "--devices", "member",
        "--canonical-member", MEMBER, "--minimum-generation", "1", "--json"]));
    assert_eq!(status["generation"], 1, "{status}");
    assert_eq!(status["pool_id"], POOL, "{status}");
    assert_eq!(status["member_id"], MEMBER, "{status}");
    assert_eq!(status["root_copies_match"], true, "{status}");
    let digest = status["root_digest"].as_str().unwrap();
    assert!(stderr.contains(&format!("Created canonical Pool {POOL} on member {MEMBER} (generation 1, root digest {digest})")), "{stderr}");

    let before = fs::read(&path).unwrap();
    let refusal = cli(dir.path(), &create);
    assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
    let report: Value = serde_json::from_slice(&refusal.stdout).unwrap();
    let reason = report["error"].as_str().unwrap();
    let stderr = run_full(&create, 1);
    assert!(stderr.contains(reason), "{stderr}");
    assert!(!stderr.contains("Created canonical Pool"), "{stderr}");
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_create_preserves_genesis_when_text_stdout_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let create = ["pool", "create", POOL, "--devices", "member", "--file-devices",
        "--canonical-member", MEMBER, "--member-bytes", "4194304", "--units", "raw"];
    let full = fs::File::options().write(true).open("/dev/full").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .current_dir(dir.path()).args(create).stdout(std::process::Stdio::from(full))
        .output().unwrap();
    let status = report(cli(dir.path(), &["pool", "status", POOL, "--devices", "member",
        "--canonical-member", MEMBER, "--minimum-generation", "1", "--json"]));
    assert_eq!(status["generation"], 1, "{status}");
    assert_eq!(status["pool_id"], POOL, "{status}");
    assert_eq!(status["member_id"], MEMBER, "{status}");
    assert_eq!(status["root_copies_match"], true, "{status}");
    let digest = status["root_digest"].as_str().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(&format!("Created canonical Pool {POOL} on member {MEMBER} (generation 1, root digest {digest})")), "{stderr}");
    assert!(stderr.contains("failed to write text create report to stdout:") && !stderr.contains("panicked"), "{stderr}");

    let before = fs::read(&path).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let refusal = cli(dir.path(), &create);
    assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
    assert!(refusal.stdout.is_empty(), "{refusal:?}");
    let machine = cli(dir.path(), &[&create[..], &["--json"]].concat());
    assert_eq!(machine.status.code(), Some(1), "{machine:?}");
    let report: Value = serde_json::from_slice(&machine.stdout).unwrap();
    let reason = report["error"].as_str().unwrap();
    assert_eq!(String::from_utf8_lossy(&refusal.stderr), format!("tidefsctl pool create: {reason}\n"));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);

    let mut fresh = create;
    fresh[4] = "another-member";
    let output = cli(dir.path(), &fresh);
    assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout),
        format!("Created canonical pool {POOL} on member {MEMBER} (4194304), generation 1\n"));
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn create_publishes_a_reopenable_genesis_and_never_reformats_a_member() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(dir.path(), args);
    let create = [
        "pool",
        "create",
        POOL,
        "--devices",
        "member",
        "--file-devices",
        "--canonical-member",
        MEMBER,
        "--member-bytes",
        "4194304",
        "--json",
    ];
    let path = dir.path().join("member");
    let refused = |out: Output, code| {
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|error| panic!("expected a JSON create refusal ({error}): {out:?}"));
        assert!(out.stderr.is_empty(), "{out:?}");
        let error = report["error"].as_str().expect("create refusal reason");
        assert_eq!(
            report,
            serde_json::json!({"ok":false,"command":"pool create","error":error})
        );
        error.to_owned()
    };
    // Unsupported options must not fall through to the legacy formatter.
    assert!(
        !run(&[&create[..], &["--redundancy", "replicated=2"]].concat())
            .status
            .success()
    );
    assert!(!path.exists());
    let mut invalid = create;
    for (size, reason) in [
        ("16EiB", "byte size overflows u64"),
        ("0.1B", "size must resolve to a whole number of bytes"),
    ] {
        invalid[9] = size;
        let diagnostic = format!("invalid --member-bytes: {reason}");
        assert_eq!(refused(run(&invalid), 2), diagnostic);
        let text = run(&invalid[..invalid.len() - 1]);
        assert_eq!(text.status.code(), Some(2), "{text:?}");
        assert!(text.stdout.is_empty());
        assert!(String::from_utf8_lossy(&text.stderr).contains(&diagnostic));
        assert!(!path.exists());
    }
    for (size, reason) in [("2097152", "InvalidCapacity"), ("2101248", "NoSpace")] {
        invalid[9] = size;
        let error = refused(run(&invalid), 1);
        assert!(error.contains(reason), "{error}");
        assert!(!path.exists());
    }
    // O_EXCL must also protect a dangling link and its not-yet-existing target.
    std::os::unix::fs::symlink("elsewhere", &path).unwrap();
    refused(run(&create), 1);
    assert_eq!(fs::read_link(&path).unwrap(), Path::new("elsewhere"));
    assert!(!dir.path().join("elsewhere").exists());
    fs::remove_file(&path).unwrap();
    let created = report(run(&create));
    assert_eq!(created["generation"], 1);
    assert_eq!(fs::metadata(&path).unwrap().len(), 4194304);
    let contents = fs::read(&path).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let error = refused(run(&create), 1);
    let text = run(&create[..create.len() - 1]);
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&text.stderr),
        format!("tidefsctl pool create: {error}\n")
    );
    assert_eq!(fs::read(&path).unwrap(), contents);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    let status_args = [
        "pool",
        "status",
        POOL,
        "--devices",
        "member",
        "--canonical-member",
        MEMBER,
        "--minimum-generation",
        "1",
        "--json",
    ];
    let status = report(run(&status_args));
    assert_eq!(status["root_copies_match"], true);
    // The unused parity is blank on a fresh pool; it needs no repair.
    assert_eq!(
        status["root_copy_repair"],
        serde_json::json!({"state":"not-needed","copies":0})
    );
    assert_eq!(status["datasets"], serde_json::json!([]));
    assert_eq!(status["member_bytes"], 4194304);
    assert_eq!(
        status["committed_append_bytes"],
        4194304 - 2 * 1048576 - 3 * 4096
    );
    for (field, expected) in [
        ("pool_id", POOL),
        ("member_id", MEMBER),
        ("format", "canonical-member-append-only"),
    ] {
        assert_eq!(status[field], expected);
        assert_eq!(created[field], expected);
    }
    assert_eq!(status["root_digest"].as_str().unwrap().len(), 64);
    assert_eq!(status["root_digest"], created["root_digest"]);

    // A noncanonical reserved byte cannot be ignored even when every body
    // byte has a valid checksum. Without the new checksum this is only a
    // damaged copy, and inspection can still report the intact backup.
    const BLOCK: usize = tidefs_canonical_frame::FRAME_BYTES;
    let mut image = contents;
    let primary = 2 * BLOCK;
    let end = primary + BLOCK - 32;
    image[end - 1] = 1;
    fs::write(&path, &image).unwrap();
    let damaged = report(run(&status_args));
    assert_eq!(damaged["root_digest"], created["root_digest"]);
    assert_eq!(damaged["root_copies_match"], false);
    let checksum = blake3::hash(&image[primary..end]);
    image[end..end + 32].copy_from_slice(checksum.as_bytes());
    fs::write(&path, &image).unwrap();
    let error = status_refusal(run(&status_args));
    assert!(error.contains("InvalidRoot"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), image);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_names_the_broken_retained_root_link() {
    use tidefs_canonical_frame::FRAME_BYTES as B;
    use tidefs_local_member::LABEL_AREA_BYTES;

    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(dir.path(), args);
    let flags = [
        "--devices",
        "member",
        "--canonical-member",
        MEMBER,
        "--json",
    ];
    report(run(&[
        &[
            "pool",
            "create",
            POOL,
            "--file-devices",
            "--member-bytes",
            "4194304",
        ][..],
        &flags,
    ]
    .concat()));
    let target = format!("{POOL}/{}", "dd".repeat(16));
    let created = report(run(&[
        &["volume", "create", &target, "--size", "8192"][..],
        &flags,
    ]
    .concat()));
    let status = [&["pool", "status", POOL][..], &flags].concat();
    let tip = created["generation"].as_u64().unwrap();
    assert!(tip >= 2);
    assert_eq!(report(run(&status))["root_digest"], created["root_digest"]);

    let above_tip = (tip + 1).to_string();
    let above_tip_status = [&status[..], &["--minimum-generation", &above_tip]].concat();
    let error = status_refusal(run(&above_tip_status));
    assert!(error.contains("RootBelowFloor"), "{error}");

    // Both copies are canonical and agree. Change only the digest of the
    // unchanged lifecycle frame; its older logical revision is not an edit.
    let path = dir.path().join("member");
    let mut image = fs::read(&path).unwrap();
    let at = (1 + (tip % 2) as usize) * B;
    let backup = image.len() - LABEL_AREA_BYTES as usize + at;
    let mut sector = image[at..at + B].to_vec();
    assert_eq!(&sector, &image[backup..backup + B]);
    const LIFECYCLE: usize = 136 + 2 * 64;
    let revision = u64::from_le_bytes(sector[LIFECYCLE + 16..LIFECYCLE + 24].try_into().unwrap());
    assert!(revision < tip);
    sector[LIFECYCLE + 32] ^= 1;
    let checksum = blake3::hash(&sector[..B - 32]);
    sector[B - 32..].copy_from_slice(checksum.as_bytes());
    for offset in [at, backup] {
        image[offset..offset + B].copy_from_slice(&sector);
    }
    fs::write(&path, &image).unwrap();
    for args in [&status, &above_tip_status] {
        let error = status_refusal(run(args));
        assert!(
            error.contains(&format!(
                "retained root generation {tip} does not follow generation {}",
                tip - 1
            )),
            "{error}"
        );
    }
    assert_eq!(fs::read(path).unwrap(), image);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_names_a_noncanonical_allocator_suffix() {
    use std::num::NonZeroU64;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::{FreshMember, MemberIdentity, PoolTree, RootSet, LABEL_AREA_BYTES};

    let dir = tempfile::tempdir().unwrap();
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let block = FRAME_BYTES as u64;
    let end = LABEL_AREA_BYTES + 8 * block;
    let aligned = LABEL_AREA_BYTES + 3 * block;
    // Build valid leaf envelopes and publish through the ordinary descriptor
    // writer, so checksum or descriptor validation cannot reject the fixture.
    for (name, start, bytes, valid) in [
        ("aligned", aligned, end - aligned, true),
        ("misaligned", aligned + 1, end - aligned - 1, false),
        ("short", aligned, end - aligned - block, false),
        ("overflow", aligned, u64::MAX, false),
    ] {
        let path = dir.path().join(name);
        let mut writer = FreshMember::create_new(&path, id, end + LABEL_AREA_BYTES).unwrap();
        let mut stage = |role: PoolTree, payload: &[u8]| {
            writer
                .persist_frame(role.key(id.pool, NonZeroU64::MIN), payload)
                .unwrap()
        };
        let mut free = metadata_leaf(2, 1, 16);
        free.extend_from_slice(&start.to_le_bytes());
        free.extend_from_slice(&bytes.to_le_bytes());
        let roots = RootSet {
            catalog: stage(PoolTree::Catalog, &metadata_leaf(1, 0, 96)),
            lifecycle: stage(PoolTree::Lifecycle, &metadata_leaf(3, 0, 16)),
            allocator: stage(PoolTree::Allocator, &free),
        };
        let stamp = writer.publish_root(roots).unwrap();
        drop(writer);
        let before = fs::read(&path).unwrap();
        let status = cli(
            dir.path(),
            &[
                "pool",
                "status",
                POOL,
                "--devices",
                name,
                "--canonical-member",
                MEMBER,
                "--json",
            ],
        );
        if valid {
            let status = report(status);
            assert_eq!(status["committed_append_bytes"], bytes);
            assert_eq!(
                status["root_digest"],
                blake3::Hash::from_bytes(stamp.digest).to_hex().as_str()
            );
        } else {
            let error = status_refusal(status);
            assert!(
                error.contains(&format!(
                    "generation 1 has invalid allocator suffix at byte {start} with length {bytes}"
                )),
                "{error}"
            );
        }
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_distinguishes_an_abandoned_slot_from_a_new_append() {
    use std::num::NonZeroU64;
    use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
    use tidefs_local_member::{FreshMember, MemberIdentity, PoolTree, RootSet, LABEL_AREA_BYTES};

    let dir = tempfile::tempdir().unwrap();
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let volume = DatasetId([0xdd; 16]);
    let block = FRAME_BYTES as u64;
    let end = LABEL_AREA_BYTES + 12 * block;
    let previous = LABEL_AREA_BYTES + 4 * block;
    let one = NonZeroU64::MIN;
    let two = NonZeroU64::new(2).unwrap();
    let map_key = |g| FrameKey {
        dataset: volume,
        kind: Kind::Metadata,
        object: ObjectId(*b"TIDE:VOL:MAP:v1\0"),
        version: g,
        ordinal: 0,
    };
    let map = metadata_leaf(4, 0, 72);
    for (name, carry_abandoned) in [("new", false), ("abandoned", true)] {
        let path = dir.path().join(name);
        let mut writer = FreshMember::create_new(&path, id, end + LABEL_AREA_BYTES).unwrap();
        let abandoned = writer.persist_frame(map_key(1), &map).unwrap();
        let first = RootSet {
            catalog: writer
                .persist_frame(
                    PoolTree::Catalog.key(id.pool, one),
                    &metadata_leaf(1, 0, 96),
                )
                .unwrap(),
            lifecycle: writer
                .persist_frame(
                    PoolTree::Lifecycle.key(id.pool, one),
                    &metadata_leaf(3, 0, 16),
                )
                .unwrap(),
            allocator: writer
                .persist_frame(
                    PoolTree::Allocator.key(id.pool, one),
                    &allocator_suffix(previous, end),
                )
                .unwrap(),
        };
        writer.publish_root(first).unwrap();

        let chosen = if carry_abandoned {
            abandoned
        } else {
            writer.persist_frame(map_key(2), &map).unwrap()
        };
        let mut catalog = metadata_leaf(1, 1, 96);
        append_volume_row(&mut catalog, volume, block, chosen);
        let current = previous
            + if carry_abandoned {
                2 * block
            } else {
                3 * block
            };
        let second = RootSet {
            catalog: writer
                .persist_frame(PoolTree::Catalog.key(id.pool, two), &catalog)
                .unwrap(),
            allocator: writer
                .persist_frame(
                    PoolTree::Allocator.key(id.pool, two),
                    &allocator_suffix(current, end),
                )
                .unwrap(),
            lifecycle: first.lifecycle,
        };
        let stamp = writer.publish_root(second).unwrap();
        drop(writer);
        let before = fs::read(&path).unwrap();
        let status = cli(
            dir.path(),
            &[
                "pool",
                "status",
                POOL,
                "--devices",
                name,
                "--canonical-member",
                MEMBER,
                "--json",
            ],
        );
        if carry_abandoned {
            let error = status_refusal(status);
            let offset = abandoned.offset;
            assert!(error.contains(&format!("generation 2 references unretained byte {offset} below the previous allocator frontier {previous}")), "{error}");
        } else {
            let status = report(status);
            assert_eq!(status["generation"], 2);
            assert_eq!(
                status["root_digest"],
                blake3::Hash::from_bytes(stamp.digest).to_hex().as_str()
            );
        }
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_checks_the_full_binding_of_a_shared_slot() {
    use std::num::NonZeroU64;
    use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
    use tidefs_local_member::{FreshMember, MemberIdentity, PoolTree, RootSet, LABEL_AREA_BYTES};

    let dir = tempfile::tempdir().unwrap();
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let volume = DatasetId([0xdd; 16]);
    let block = FRAME_BYTES as u64;
    let end = LABEL_AREA_BYTES + 12 * block;
    let one = NonZeroU64::MIN;
    let two = NonZeroU64::new(2).unwrap();
    let mut failures = Vec::new();
    for (name, conflict_generation) in [
        ("exact", None),
        ("within-root", Some(1)),
        ("across-roots", Some(2)),
    ] {
        let path = dir.path().join(name);
        let mut writer = FreshMember::create_new(&path, id, end + LABEL_AREA_BYTES).unwrap();
        let map = writer
            .persist_frame(
                FrameKey {
                    dataset: volume,
                    kind: Kind::Metadata,
                    object: ObjectId(*b"TIDE:VOL:MAP:v1\0"),
                    version: 1,
                    ordinal: 0,
                },
                &metadata_leaf(4, 0, 72),
            )
            .unwrap();
        let catalog = |conflict| {
            let mut rows = metadata_leaf(1, if conflict == Some(1) { 2 } else { 1 }, 96);
            let mut placement = map;
            if conflict == Some(2) {
                placement.frame.digest[0] ^= 1;
            }
            append_volume_row(&mut rows, volume, block, placement);
            if conflict == Some(1) {
                // The second volume implies a different logical key at the same slot.
                append_volume_row(&mut rows, DatasetId([0xee; 16]), block, map);
            }
            rows
        };
        let first = RootSet {
            catalog: writer
                .persist_frame(
                    PoolTree::Catalog.key(id.pool, one),
                    &catalog(conflict_generation.filter(|&g| g == 1)),
                )
                .unwrap(),
            lifecycle: writer
                .persist_frame(
                    PoolTree::Lifecycle.key(id.pool, one),
                    &metadata_leaf(3, 0, 16),
                )
                .unwrap(),
            allocator: writer
                .persist_frame(
                    PoolTree::Allocator.key(id.pool, one),
                    &allocator_suffix(LABEL_AREA_BYTES + 4 * block, end),
                )
                .unwrap(),
        };
        let stamp = writer.publish_root(first).unwrap();
        let stamp = if conflict_generation == Some(1) {
            stamp
        } else {
            let updated = if conflict_generation == Some(2) {
                writer
                    .persist_frame(PoolTree::Catalog.key(id.pool, two), &catalog(Some(2)))
                    .unwrap()
            } else {
                first.catalog
            };
            let frontier = LABEL_AREA_BYTES
                + if conflict_generation == Some(2) {
                    6 * block
                } else {
                    5 * block
                };
            let allocator = writer
                .persist_frame(
                    PoolTree::Allocator.key(id.pool, two),
                    &allocator_suffix(frontier, end),
                )
                .unwrap();
            writer
                .publish_root(RootSet {
                    catalog: updated,
                    allocator,
                    ..first
                })
                .unwrap()
        };
        drop(writer);
        let before = fs::read(&path).unwrap();
        let status = cli(
            dir.path(),
            &[
                "pool",
                "status",
                POOL,
                "--devices",
                name,
                "--canonical-member",
                MEMBER,
                "--json",
            ],
        );
        if let Some(generation) = conflict_generation {
            let error = status_refusal(status);
            if !error.contains(&format!(
                "generation {generation} conflicts with the retained binding at byte {}",
                map.offset
            )) {
                failures.push((name, error));
            }
        } else {
            let status = report(status);
            assert_eq!(status["generation"], 2);
            assert_eq!(
                status["root_digest"],
                blake3::Hash::from_bytes(stamp.digest).to_hex().as_str()
            );
        }
        assert_eq!(fs::read(path).unwrap(), before);
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_distinguishes_relocation_from_rebinding_a_frame_key() {
    use std::num::NonZeroU64;
    use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES, MAX_PAYLOAD};
    use tidefs_local_member::{FreshMember, MemberIdentity, PoolTree, RootSet, LABEL_AREA_BYTES};

    let dir = tempfile::tempdir().unwrap();
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let volume = DatasetId([0xdd; 16]);
    let block = FRAME_BYTES as u64;
    let end = LABEL_AREA_BYTES + 12 * block;
    let one = NonZeroU64::MIN;
    let two = NonZeroU64::new(2).unwrap();
    let key = FrameKey {
        kind: Kind::Metadata,
        object: ObjectId(*b"TIDE:VOL:MAP:v1\0"),
        version: 1,
        ordinal: 0,
        dataset: volume,
    };
    let empty_map = metadata_leaf(4, 0, 72);
    for (name, conflict) in [("moved", false), ("rebound", true)] {
        let path = dir.path().join(name);
        let mut writer = FreshMember::create_new(&path, id, end + LABEL_AREA_BYTES).unwrap();
        let original = writer.persist_frame(key, &empty_map).unwrap();
        let mut catalog = metadata_leaf(1, 1, 96);
        append_volume_row(&mut catalog, volume, block, original);
        let first = RootSet {
            catalog: writer
                .persist_frame(PoolTree::Catalog.key(id.pool, one), &catalog)
                .unwrap(),
            lifecycle: writer
                .persist_frame(
                    PoolTree::Lifecycle.key(id.pool, one),
                    &metadata_leaf(3, 0, 16),
                )
                .unwrap(),
            allocator: writer
                .persist_frame(
                    PoolTree::Allocator.key(id.pool, one),
                    &allocator_suffix(LABEL_AREA_BYTES + 4 * block, end),
                )
                .unwrap(),
        };
        writer.publish_root(first).unwrap();

        let mut map = empty_map.clone();
        if conflict {
            // A fully checksummed alternative map of the same version. The
            // bytes are valid for that volume but are not its retained identity.
            let data = writer
                .persist_frame(
                    FrameKey {
                        kind: Kind::Data,
                        object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
                        ..key
                    },
                    &[0x37; MAX_PAYLOAD],
                )
                .unwrap();
            map = metadata_leaf(4, 1, 72);
            map.extend_from_slice(&0u64.to_le_bytes());
            map.extend_from_slice(&data.offset.to_le_bytes());
            map.extend_from_slice(&data.allocation_generation.get().to_le_bytes());
            map.extend_from_slice(&data.frame.key.version.to_le_bytes());
            map.extend_from_slice(&data.frame.payload_len.to_le_bytes());
            map.extend_from_slice(&1u32.to_le_bytes());
            map.extend_from_slice(&data.frame.digest);
        }
        let moved = writer.persist_frame(key, &map).unwrap();
        assert_ne!(original.offset, moved.offset);
        let mut catalog = metadata_leaf(1, 1, 96);
        append_volume_row(&mut catalog, volume, block, moved);
        let frontier = LABEL_AREA_BYTES + if conflict { 8 * block } else { 7 * block };
        let second = RootSet {
            catalog: writer
                .persist_frame(PoolTree::Catalog.key(id.pool, two), &catalog)
                .unwrap(),
            allocator: writer
                .persist_frame(
                    PoolTree::Allocator.key(id.pool, two),
                    &allocator_suffix(frontier, end),
                )
                .unwrap(),
            ..first
        };
        let stamp = writer.publish_root(second).unwrap();
        drop(writer);
        let before = fs::read(&path).unwrap();
        let status = cli(
            dir.path(),
            &[
                "pool",
                "status",
                POOL,
                "--devices",
                name,
                "--canonical-member",
                MEMBER,
                "--json",
            ],
        );
        if conflict {
            let error = status_refusal(status);
            assert!(
                error.contains(&format!(
                    "generation 2 has conflicting contents for frame revision 1 at byte {}",
                    moved.offset
                )),
                "{error}"
            );
        } else {
            assert_eq!(
                report(status)["root_digest"],
                blake3::Hash::from_bytes(stamp.digest).to_hex().as_str()
            );
        }
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_dataset_creation_keeps_the_verified_root_on_stdout_failure() {
    use std::process::Stdio;
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let identity = MemberIdentity { pool: [0xaa; 16], member: [0xbb; 16] };
    drop(LocalPool::create_new(&path, identity, 2 * LABEL_AREA_BYTES + 40 * 4096).unwrap());
    let flags = ["--devices", "member", "--canonical-member", MEMBER];
    let status = || report(cli(dir.path(), &[&["pool", "status", POOL, "--json"][..], &flags].concat()));
    let mut before = status();
    for (kind, id, extra) in [
        ("filesystem", "cc".repeat(16), &["--json"][..]),
        ("volume", "dd".repeat(16), &["--size", "8192"][..]),
    ] {
        let target = format!("{POOL}/{id}");
        let args = [kind, "create", &target];
        let full = fs::File::options().write(true).open("/dev/full").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .current_dir(dir.path()).args(args).args(flags).args(extra)
            .stdout(Stdio::from(full)).output().unwrap();
        let after = status();
        let row = after["datasets"].as_array().unwrap().iter()
            .find(|row| row["dataset_id"] == id).unwrap();
        assert_eq!(row["type"], kind, "{row}");
        if kind == "volume" {
            assert_eq!(row["volume_capacity_bytes"], 8192, "{row}");
        }
        assert!(after["generation"].as_u64().unwrap() > before["generation"].as_u64().unwrap());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(&format!("Created canonical {kind} {target} on member {MEMBER}")), "{stderr}");
        assert!(stderr.contains(&format!("generation {}", after["generation"])), "{stderr}");
        assert!(stderr.contains(after["root_digest"].as_str().unwrap()), "{stderr}");
        assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");
        if kind == "volume" {
            assert!(stderr.contains("capacity=8192 bytes"), "{stderr}");
        }
        let settled = fs::read(&path).unwrap();
        let retry = cli(dir.path(), &[&args, &flags[..], extra].concat());
        assert_eq!(retry.status.code(), Some(1), "{retry:?}");
        assert_eq!(fs::read(&path).unwrap(), settled);
        before = after;
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn offline_dataset_creation_checks_admission_before_takeover() {
    use tidefs_local_member::{
        DatasetId, MemberIdentity, MemberReader, ReadOnlyNamespace, LABEL_AREA_BYTES,
    };
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(dir.path(), args);
    let identity = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let path = dir.path().join("member");
    let flags = [
        "--devices",
        "member",
        "--canonical-member",
        MEMBER,
        "--json",
    ];
    let fs_target = format!("{POOL}/{}", "ff".repeat(16));
    let vol_target = format!("{POOL}/{}", "dd".repeat(16));
    let size = (2 * LABEL_AREA_BYTES + 11 * 4096).to_string(); // just fits all three publications
    let created = report(run(&[
        &[
            "pool",
            "create",
            POOL,
            "--member-bytes",
            &size,
            "--file-devices",
        ][..],
        &flags,
    ]
    .concat()));
    let create_fs = [&["dataset", "create", "filesystem", &fs_target][..], &flags].concat();
    let create_volume = [
        &["ds", "mk", "vol", &vol_target, "--size", "8192"][..],
        &flags,
    ]
    .concat();
    let refused = |args: &[&str], reason: &str| {
        let output = run(args);
        assert!(!output.status.success());
        let error: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(error["error"].as_str().unwrap().contains(reason), "{error}");
    };
    let report_status = || report(run(&[&["pool", "status", POOL][..], &flags].concat()));
    refused(
        &[&create_fs[..], &["--minimum-generation", "2"]].concat(),
        "RootBelowFloor",
    );
    assert_eq!(report_status()["root_digest"], created["root_digest"]);
    let fs = report(run(&create_fs));
    let ns = ReadOnlyNamespace::open(
        &path,
        identity,
        DatasetId([0xff; 16]),
        fs["generation"].as_u64().unwrap(),
    )
    .unwrap();
    assert!(ns.entries().unwrap().is_empty());
    refused(&create_volume, "MemberBusy");
    drop(ns);
    // A volume may not claim the ID of an existing filesystem.
    refused(
        &[
            &["volume", "create", &fs_target, "--size", "8192"][..],
            &flags,
        ]
        .concat(),
        "VolumeExists",
    );
    assert_eq!(report_status()["root_digest"], fs["root_digest"]);
    let volume = report(run(&create_volume));
    let member = MemberReader::open(&path, identity).unwrap();
    let view = member
        .recover_pool(volume["generation"].as_u64().unwrap())
        .unwrap();
    let vol = DatasetId([0xdd; 16]);
    assert_eq!(view.volume_capacity(vol), Some(8192));
    assert_eq!(view.read_volume(vol, 8188, 4).unwrap(), [0; 4]);
    drop(member);
    let unused = format!("{POOL}/{}", "ee".repeat(16));
    let contents = fs::read(&path).unwrap();
    refused(
        &[&["filesystem", "create", &unused][..], &flags].concat(),
        "NoSpace",
    );
    assert_eq!(fs::read(&path).unwrap(), contents);
    let status = report_status();
    assert_eq!(status["root_digest"], volume["root_digest"]);
    assert_eq!(status["committed_append_bytes"], 0);
    assert_eq!(
        status["datasets"],
        serde_json::json!([
            {"dataset_id":"dd".repeat(16), "type":"volume", "volume_capacity_bytes":8192,"volume_mapped_bytes":0,"volume_hole_bytes":8192},
            {"dataset_id":"ff".repeat(16), "type":"filesystem","filesystem_names":0,"filesystem_files":0,"filesystem_logical_bytes":0}
        ])
    );

    let plain = run(&[&["pool", "status", POOL][..], &flags[..flags.len() - 1]].concat());
    assert!(plain.status.success());
    let text = String::from_utf8(plain.stdout).unwrap();
    assert!(text.contains("Datasets: 2"));
    assert!(text.contains(&format!("volume {}: 8 KiB logical", "dd".repeat(16))));
    assert!(text.contains(&format!("filesystem {}", "ff".repeat(16))));

    // Corrupt only the volume's own metadata frame. Both root descriptors and
    // the catalog still verify; status must not print even the intact filesystem.
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let offsets: Vec<_> = contents
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, frame)| &frame[..8] == b"TIDEFRM\0" && frame[48..64] == [0xdd; 16])
        .map(|(index, _)| (index * FRAME_BYTES + HEADER_BYTES) as u64)
        .collect();
    let [offset] = offsets[..] else {
        panic!("expected one empty volume frame")
    };
    let raw = fs::OpenOptions::new().write(true).open(path).unwrap();
    raw.write_all_at(&[contents[offset as usize] ^ 1], offset)
        .unwrap();
    raw.sync_all().unwrap();
    for opts in [&flags[..], &flags[..flags.len() - 1]] {
        // Even the correct descriptor digest is not a substitute for checking its children.
        let output = run(&[
            &["pool", "status", POOL][..],
            opts,
            &[
                "--expected-root-digest",
                status["root_digest"].as_str().unwrap(),
            ],
        ]
        .concat());
        let error = if opts.contains(&"--json") {
            status_refusal(output)
        } else {
            assert!(!output.status.success() && output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert!(error.contains("DigestMismatch"), "{error}");
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn stale_inspection_cannot_select_a_retained_root_or_repair_the_member() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(t.path(), args);
    let flags = [
        "--devices",
        "member",
        "--canonical-member",
        MEMBER,
        "--json",
    ];
    let status = || report(run(&[&["pool", "status", POOL][..], &flags].concat()));
    report(run(&[
        &[
            "pool",
            "create",
            POOL,
            "--file-devices",
            "--member-bytes",
            "4194304",
        ][..],
        &flags,
    ]
    .concat()));
    let old = status();
    let path = t.path().join("member");
    // One ordinary takeover advances the tip but retains the inspected genesis.
    let member = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    drop(LocalPool::import(&path, member, 1).unwrap());
    // Lose the backup at even parity. Recovery selects generation 2;
    // starting a takeover before checking the digest would repair this sector.
    let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.write_all_at(
        &[0; 4096],
        f.metadata().unwrap().len() - LABEL_AREA_BYTES + 4096,
    )
    .unwrap();
    f.sync_all().unwrap();
    drop(f);
    let current = status();
    assert_eq!(current["generation"], 2);
    assert_eq!(current["root_copies_match"], false);
    assert_ne!(current["root_digest"], old["root_digest"]);
    let fs_target = format!("{POOL}/{}", "cc".repeat(16));
    let vol_target = format!("{POOL}/{}", "dd".repeat(16));
    let create_fs = [&["filesystem", "create", &fs_target][..], &flags].concat();
    let create_vol = [
        &["volume", "create", &vol_target, "--size", "8192"][..],
        &flags,
    ]
    .concat();
    let invoke = |args: &[&str], floor, tip: &Value| {
        run(&[
            args,
            &[
                "--minimum-generation",
                floor,
                "--expected-root-digest",
                tip["root_digest"].as_str().unwrap(),
            ],
        ]
        .concat())
    };
    let before = fs::read(&path).unwrap();
    for (out, reason) in [
        (invoke(&create_fs, "1", &old), "RootDigestMismatch"),
        (invoke(&create_vol, "3", &current), "RootBelowFloor"),
    ] {
        assert!(!out.status.success());
        let e: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(e["error"].as_str().unwrap().contains(reason), "{e}");
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    let created = report(invoke(&create_fs, "2", &current));
    let next = status();
    assert_eq!(next["root_digest"], created["root_digest"]);
    assert_eq!(next["root_copies_match"], true);
    let volume = report(invoke(&create_vol, "2", &next));
    let last = status();
    assert_eq!(last["root_digest"], volume["root_digest"]);
    assert_eq!(last["datasets"].as_array().unwrap().len(), 2);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_inventory_reports_stdout_failures_without_panicking() {
    use std::{fs::OpenOptions, process::Stdio};
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("member");
    let id = MemberIdentity { pool: [0xaa; 16], member: [0xbb; 16] };
    let volume = DatasetId([0xdd; 16]);
    let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 40 * 4096).unwrap();
    pool.create_volume(volume, 8192).unwrap();
    drop(pool);
    LocalPool::snapshot_volume_offline(&path, id, 0, volume, [0xee; 16]).unwrap();
    let before = fs::read(&path).unwrap();

    for (noun, verb) in [("pool", "status"), ("snapshot", "list")] {
        for (json, refused) in [(false, false), (true, false), (true, true)] {
            let command = || {
                let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
                cmd.current_dir(work.path())
                    .args([noun, verb, POOL, "--devices", "member", "--canonical-member", MEMBER]);
                if refused {
                    cmd.args(["--minimum-generation", "99"]);
                }
                cmd.args(json.then_some("--json"));
                cmd
            };
            let control = command().output().unwrap();
            assert_eq!(control.status.code(), Some(i32::from(refused)), "{control:?}");
            assert!(control.stderr.is_empty(), "{control:?}");
            if json {
                let report: Value = serde_json::from_slice(&control.stdout).unwrap();
                if refused {
                    assert_eq!(report["ok"], false, "{report}");
                    assert!(report["error"].as_str().unwrap().contains("RootBelowFloor"), "{report}");
                    assert!(report.get("volume_snapshots").is_none(), "{report}");
                } else {
                    assert_eq!(report["volume_snapshots"][0]["snapshot_id"], "ee".repeat(16));
                }
            } else {
                assert!(String::from_utf8_lossy(&control.stdout).contains("volume snapshot"), "{control:?}");
            }
            let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
            let failed = command().stdout(Stdio::from(full)).output().unwrap();
            let stderr = String::from_utf8_lossy(&failed.stderr);
            assert_eq!(failed.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains(&format!("tidefsctl {noun} {verb}: failed to write stdout:")), "{stderr}");
            assert_eq!(stderr.contains("RootBelowFloor"), refused, "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
        }
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn offline_status_confirms_the_selected_tip_not_just_its_generation() {
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let left = t.path().join("left");
    let right = t.path().join("right");
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let filesystem = DatasetId([0xcc; 16]);
    let volume = DatasetId([0xdd; 16]);
    let mut pool = LocalPool::create_new(&left, id, 2 * LABEL_AREA_BYTES + 40 * 4096).unwrap();
    pool.create_filesystem(filesystem).unwrap();
    pool.create_file(filesystem, b"entry", b"abc").unwrap();
    pool.create_volume(volume, 8192).unwrap();
    pool.write_volume(volume, 8191, b"*").unwrap();
    drop(pool);
    fs::copy(&left, &right).unwrap();
    let fork = |path, byte: u8| {
        let mut pool = LocalPool::import(path, id, 5).unwrap();
        let retained = pool.view().unwrap().stamp();
        pool.write_volume(volume, 8191, &[byte]).unwrap();
        retained
    };
    let retained = fork(&left, b'x');
    assert_eq!(fork(&right, b'y'), retained);
    let status = |file, extra: &[&str]| {
        cli(
            t.path(),
            &[
                &[
                    "pool",
                    "status",
                    POOL,
                    "--devices",
                    file,
                    "--canonical-member",
                    MEMBER,
                ][..],
                extra,
            ]
            .concat(),
        )
    };
    let inspect = |file| {
        report(status(
            file,
            &[
                "--minimum-generation",
                "7",
                "--check-append-space",
                "--json",
            ],
        ))
    };
    let a = inspect("left");
    let b = inspect("right");
    assert_eq!(a["generation"], 7);
    assert_eq!(a["generation"], b["generation"]);
    // The graphs differ by one data byte, not by any reported inventory total.
    assert_eq!(a["datasets"], b["datasets"]);
    assert_eq!(a["datasets"][0]["filesystem_logical_bytes"], 3);
    assert_eq!(a["datasets"][1]["volume_mapped_bytes"], 128);
    assert_eq!(a["datasets"][1]["volume_hole_bytes"], 8064);
    assert_eq!(a["append_recovery"], b["append_recovery"]);
    assert_ne!(a["root_digest"], b["root_digest"]);
    let digest = a["root_digest"].as_str().unwrap();
    let before = fs::read(&left).unwrap();
    let other = fs::read(&right).unwrap();
    let exact = [
        "--expected-root-digest",
        digest,
        "--minimum-generation",
        "7",
        "--check-append-space",
        "--json",
    ];
    assert_eq!(report(status("left", &exact)), a);
    let refuse = |out: Output, reason: &str| {
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    // Same generation, member identity, inventory and free space; different data.
    let error = status_refusal(status("right", &exact));
    assert!(error.contains("RootDigestMismatch"), "{error}");
    let error = status_refusal(status("missing", &["--json"]));
    assert!(error.contains("No such file"), "{error}");
    // A surviving older descriptor is not a request for a historical report.
    let previous = blake3::Hash::from_bytes(retained.digest).to_hex();
    refuse(
        status("left", &["--expected-root-digest", previous.as_str()]),
        "RootDigestMismatch",
    );
    refuse(
        status(
            "left",
            &[
                "--expected-root-digest",
                digest,
                "--minimum-generation",
                "8",
            ],
        ),
        "RootBelowFloor",
    );
    assert!(before == fs::read(&left).unwrap() && other == fs::read(&right).unwrap());
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn abandoned_append_charges_one_allocator_frame_before_dataset_takeover() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_member::LABEL_AREA_BYTES;
    for slots in [9, 10] {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("member");
        let run = |args: &[&str]| {
            cli(
                d.path(),
                &[
                    args,
                    &[
                        "--canonical-member",
                        MEMBER,
                        "--devices",
                        "member",
                        "--json",
                    ],
                ]
                .concat(),
            )
        };
        let bytes = (2 * LABEL_AREA_BYTES + slots * 4096).to_string();
        let genesis = report(run(&[
            "pool",
            "create",
            POOL,
            "--file-devices",
            "--member-bytes",
            &bytes,
        ]));
        let raw = fs::OpenOptions::new().write(true).open(&path).unwrap();
        raw.write_all_at(&[0x5a], LABEL_AREA_BYTES + 3 * 4096)
            .unwrap();
        raw.sync_all().unwrap();
        drop(raw);
        let before = fs::read(&path).unwrap();
        let new = run(&[
            "filesystem",
            "create",
            &format!("{POOL}/{}", "cc".repeat(16)),
        ]);
        if slots == 9 {
            assert!(!new.status.success());
            assert!(
                serde_json::from_slice::<Value>(&new.stdout).unwrap()["error"]
                    .as_str()
                    .unwrap()
                    .contains("NoSpace")
            );
            assert!(fs::read(&path).unwrap() == before);
            let status = report(run(&["pool", "status", POOL]));
            assert_eq!(status["root_digest"], genesis["root_digest"]);
        } else {
            let new = report(new);
            assert_eq!(new["generation"], 3);
            assert_eq!(
                report(run(&["pool", "status", POOL, "--minimum-generation", "3"]))["root_digest"],
                new["root_digest"]
            );
        }
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn inspect_torn_append_space_without_taking_ownership() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_member::{Error, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

    const B: u64 = 4096;
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let dir = tempfile::tempdir().unwrap();
    let size = 2 * LABEL_AREA_BYTES + 16 * B;
    let end = size - LABEL_AREA_BYTES;
    // Number of blank frames after the torn frame, or None for a clean image.
    for (name, tail) in [
        ("clean", None),
        ("usable", Some(4)),
        ("exact", Some(1)),
        ("short", Some(0)),
    ] {
        let path = dir.path().join(name);
        let owner = LocalPool::create_new(&path, id, size).unwrap();
        let view = owner.view().unwrap();
        let committed = view.remaining_append_bytes();
        let digest = blake3::Hash::from_bytes(view.stamp().digest).to_hex();
        drop(owner);
        if let Some(tail) = tail {
            let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
            // A partial frame after an unallocated gap, not valid user data.
            f.write_all_at(b"x", end - (1 + tail) * B + 19).unwrap();
            f.sync_all().unwrap();
        }
        let before = fs::read(&path).unwrap();
        let args = [
            "pool",
            "status",
            POOL,
            "--devices",
            name,
            "--canonical-member",
            MEMBER,
        ];
        let normal = report(cli(dir.path(), &[&args[..], &["--json"]].concat()));
        assert_eq!(normal["committed_append_bytes"], committed);
        assert!(normal.get("append_recovery").is_none());
        let checked = report(cli(
            dir.path(),
            &[
                &args[..],
                &[
                    "--expected-root-digest",
                    digest.as_str(),
                    "--check-append-space",
                    "--json",
                ],
            ]
            .concat(),
        ));
        // The digest still identifies the committed tip, not the abandoned tail.
        assert_eq!(checked["root_digest"], digest.as_str());
        let expected = match tail {
            None => Some(committed),
            Some(n) => n.checked_sub(1).map(|frames| frames * B),
        };
        assert_eq!(
            checked["append_recovery"],
            serde_json::json!({
                "abandoned_prefix_bytes": tail.map_or(0, |frames| committed - frames * B),
                "post_takeover_append_bytes": expected,
            })
        );
        let plain = cli(dir.path(), &[&args[..], &["--check-append-space", "--units=raw"]].concat());
        assert!(plain.status.success());
        let msg = expected.map_or_else(
            || "No room for the takeover allocator".to_owned(),
            |n| format!("Append space after takeover: {n} (space check only)"),
        );
        assert!(String::from_utf8_lossy(&plain.stdout).contains(&msg));
        assert_eq!(before, fs::read(&path).unwrap());
        match (expected, LocalPool::import(&path, id, 1)) {
            (Some(expected), Ok(owner)) => {
                assert_eq!(owner.view().unwrap().remaining_append_bytes(), expected)
            }
            (None, Err(Error::NoSpace)) => assert_eq!(before, fs::read(&path).unwrap()),
            _ => panic!("{name}: writable import disagreed with the space check"),
        }
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn offline_volume_create_reserves_torn_data_but_not_trailing_zero_extents() {
    use std::{fs::OpenOptions, os::unix::fs::FileExt};
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let size = 2 * LABEL_AREA_BYTES + 136 * 4096;
    let end = size - LABEL_AREA_BYTES;
    for (name, full) in [("room", false), ("full", true)] {
        let path = t.path().join(name);
        let p = LocalPool::create_new(&path, id, size).unwrap();
        let start = end - p.view().unwrap().remaining_append_bytes();
        drop(p);
        let f = OpenOptions::new().write(true).open(&path).unwrap();
        // A sparse gap before the torn byte and allocated but zero-filled
        // blocks after it: extent allocation alone gives the wrong answer.
        let mark = if full {
            end - 1
        } else {
            start + 2 * 128 * 1024
        };
        f.write_all_at(b"!", start + 1).unwrap();
        f.write_all_at(b"?", mark).unwrap();
        if !full {
            f.write_all_at(&[0; 8192], end - 8192).unwrap();
        }
        f.sync_all().unwrap();
        drop(f);
        let before = fs::read(&path).unwrap();
        let target = format!("{POOL}/{}", "dd".repeat(16));
        let opts = ["--devices", name, "--canonical-member", MEMBER, "--json"];
        let got = cli(
            t.path(),
            &[&["volume", "create", &target, "--size", "8192"][..], &opts].concat(),
        );
        let after = fs::read(&path).unwrap();
        if full {
            assert!(!got.status.success());
            let why: Value = serde_json::from_slice(&got.stdout).unwrap();
            assert!(why["error"].as_str().unwrap().contains("NoSpace"), "{why}");
            assert!(before == after);
        } else {
            report(got);
            let next = (mark / 4096 + 1) * 4096;
            assert!(before[start as usize..next as usize] == after[start as usize..next as usize]);
            // Exactly one takeover allocator and three volume creation frames.
            let status = report(cli(
                t.path(),
                &[&["pool", "status", POOL][..], &opts].concat(),
            ));
            assert_eq!(status["committed_append_bytes"], end - next - 4 * 4096);
            assert_eq!(status["datasets"][0]["volume_capacity_bytes"], 8192);
        }
    }
}

#[test]
#[ignore = "requires Linux procfs process I/O accounting and a local backing filesystem that reports holes"]
fn append_space_check_does_not_read_a_reported_sparse_gap() {
    use rustix::fs::{seek, SeekFrom};
    use std::{io::Read, os::unix::fs::FileExt, process::Stdio};
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let end = LABEL_AREA_BYTES + 64 * 1024 * 1024;
    let owner = LocalPool::create_new(
        &path,
        MemberIdentity {
            pool: [0xaa; 16],
            member: [0xbb; 16],
        },
        end + LABEL_AREA_BYTES,
    )
    .unwrap();
    let committed = owner.view().unwrap().remaining_append_bytes();
    drop(owner);
    let raw = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mark = end - committed + 2 * 4096;
    raw.write_all_at(b"!", mark).unwrap();
    raw.sync_all().unwrap();
    // Verify the fixture really offers the optimization. Its valid backup
    // label is data beyond the interval, not part of the free suffix.
    let hole = seek(&raw, SeekFrom::Hole(mark)).unwrap();
    let next = seek(&raw, SeekFrom::Data(hole)).unwrap();
    assert!(
        end.min(next) - hole > 48 * 1024 * 1024,
        "backing store did not report the sparse gap"
    );
    let status = |inspect| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args([
            "pool",
            "status",
            POOL,
            "--canonical-member",
            MEMBER,
            "--devices",
        ])
        .arg(&path)
        .arg("--json");
        if inspect {
            cmd.arg("--check-append-space");
        }
        let mut child = cmd.stdout(Stdio::piped()).spawn().unwrap();
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        // Sample this invocation only, after output closes but before reaping.
        let counters = fs::read_to_string(format!("/proc/{}/io", child.id())).unwrap();
        assert!(child.wait().unwrap().success());
        let reads = counters
            .lines()
            .find_map(|s| s.strip_prefix("rchar: "))
            .unwrap()
            .parse::<u64>()
            .unwrap();
        (serde_json::from_slice::<Value>(&out).unwrap(), reads)
    };
    let (normal, baseline) = status(false);
    let (checked, reads) = status(true);
    assert_eq!(normal["root_digest"], checked["root_digest"]);
    assert_eq!(
        checked["append_recovery"],
        serde_json::json!({"abandoned_prefix_bytes":3*4096,"post_takeover_append_bytes":committed-4*4096})
    );
    eprintln!("append-space status read {reads} bytes; ordinary status read {baseline}");
    assert!(
        reads <= baseline + 2 * 1024 * 1024,
        "sparse status read {reads} bytes vs ordinary status {baseline}"
    );
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_distinguishes_blank_torn_and_whole_first_use_labels() {
    use std::{fs::OpenOptions, os::unix::fs::FileExt};
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 20 * 4096;
    let mut pool = LocalPool::create_new(
        &path,
        MemberIdentity {
            pool: [0xaa; 16],
            member: [0xbb; 16],
        },
        size,
    )
    .unwrap();
    pool.create_volume(DatasetId([0xdd; 16]), 8192).unwrap();
    drop(pool);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut one = [0; 4096];
    let mut two = [0; 4096];
    let blank = [0; 4096];
    file.read_exact_at(&mut one, 8192).unwrap();
    file.read_exact_at(&mut two, 4096).unwrap();
    let mut torn1 = blank;
    let mut torn2 = blank;
    torn1[..88].copy_from_slice(&one[..88]);
    torn2[..88].copy_from_slice(&two[..88]);
    let check = |p1: &[u8; 4096],
                 b1: &[u8; 4096],
                 p2: &[u8; 4096],
                 b2: &[u8; 4096],
                 floor: &str,
                 expected: Result<u64, &str>| {
        let backup = size - LABEL_AREA_BYTES;
        for (off, bytes) in [
            (8192, p1),
            (backup + 8192, b1),
            (4096, p2),
            (backup + 4096, b2),
        ] {
            file.write_all_at(bytes, off).unwrap();
        }
        file.sync_all().unwrap();
        let before = fs::read(&path).unwrap();
        let output = cli(
            t.path(),
            &[
                "pool",
                "status",
                POOL,
                "--devices",
                "member",
                "--canonical-member",
                MEMBER,
                "--minimum-generation",
                floor,
                "--json",
            ],
        );
        assert!(
            fs::read(&path).unwrap() == before,
            "status changed a descriptor"
        );
        match expected {
            Ok(g) => {
                let json = report(output);
                assert_eq!(json["generation"], g);
                assert_eq!(
                    json["datasets"].as_array().unwrap().len(),
                    if g == 1 { 0 } else { 1 }
                );
            }
            Err(e) => {
                let diagnostic = status_refusal(output);
                assert!(diagnostic.contains(e), "expected {e}: {diagnostic}");
            }
        }
    };
    check(&blank, &blank, &blank, &blank, "1", Err("NoPublishedRoot"));
    check(
        &blank,
        &torn1,
        &blank,
        &blank,
        "1",
        Err("odd root pair has no valid copy (primary: blank, backup: damaged)"),
    );
    check(&blank, &one, &blank, &blank, "1", Ok(1));
    check(&torn1, &one, &blank, &blank, "2", Err("RootBelowFloor"));
    check(&one, &one, &blank, &blank, "1", Ok(1));
    check(
        &one,
        &one,
        &blank,
        &torn2,
        "1",
        Err("even root pair has no valid copy (primary: blank, backup: damaged)"),
    );
    // A lower floor is not proof that this ambiguous pair never held a newer root.
    let before = fs::read(&path).unwrap();
    let out = cli(
        t.path(),
        &[
            "filesystem",
            "create",
            &format!("{POOL}/{}", "cc".repeat(16)),
            "--devices",
            "member",
            "--canonical-member",
            MEMBER,
            "--minimum-generation",
            "1",
            "--json",
        ],
    );
    assert!(!out.status.success());
    let problem: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        problem["error"]
            .as_str()
            .unwrap()
            .contains("even root pair has no valid copy"),
        "{problem}"
    );
    assert!(
        fs::read(&path).unwrap() == before,
        "refused writer changed member"
    );
    check(
        &one,
        &one,
        &torn2,
        &blank,
        "1",
        Err("even root pair has no valid copy (primary: damaged, backup: blank)"),
    );
    check(
        &one,
        &one,
        &torn2,
        &torn2,
        "1",
        Err("even root pair has no valid copy (primary: damaged, backup: damaged)"),
    );
    check(&one, &one, &blank, &two, "2", Ok(2));
    check(&one, &one, &torn2, &two, "2", Ok(2));
    check(&one, &one, &two, &two, "3", Err("RootBelowFloor"));
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn offline_volume_status_counts_only_current_mapped_logical_bytes() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let vol = DatasetId([0xdd; 16]);
    let cap = 12288;
    let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    pool.create_volume(vol, cap).unwrap();
    let chunk = MAX_PAYLOAD as u64;
    pool.write_volume(vol, chunk, b"old").unwrap();
    pool.write_volume(vol, chunk, b"new").unwrap();
    pool.write_volume(vol, cap - 1, b"!").unwrap();
    let huge = DatasetId([0xee; 16]);
    let huge_cap = u64::MAX - 4095; // Largest 4 KiB aligned logical capacity.
    pool.create_volume(huge, huge_cap).unwrap();
    let last = pool.write_volume(huge, huge_cap - 1, b"z").unwrap();
    drop(pool);
    // One full 4032-byte chunk, one short 192-byte tail. Two chunks are holes.
    // The superseded data frame remains on the member but not in this map.
    let before = fs::read(&path).unwrap();
    let args = [
        "pool",
        "status",
        POOL,
        "--devices",
        "member",
        "--canonical-member",
        MEMBER,
    ];
    let json = report(cli(t.path(), &[&args[..], &["--json"]].concat()));
    assert_eq!(json["generation"], last.generation.get());
    let row = &json["datasets"][0];
    assert_eq!(row["volume_capacity_bytes"], cap);
    assert_eq!(
        row["volume_mapped_bytes"], 4224,
        "missing or incorrect mapped-byte report"
    );
    assert_eq!(row["volume_hole_bytes"], 8064);
    let tail = huge_cap % chunk;
    assert_ne!(tail, 0);
    let huge_row = &json["datasets"][1];
    assert_eq!(huge_row["volume_capacity_bytes"].as_u64(), Some(huge_cap));
    assert_eq!(huge_row["volume_mapped_bytes"].as_u64(), Some(tail));
    assert_eq!(
        huge_row["volume_hole_bytes"].as_u64(),
        Some(huge_cap - tail)
    );
    let plain = cli(t.path(), &args);
    assert!(plain.status.success());
    assert!(String::from_utf8(plain.stdout)
        .unwrap()
        .contains("12 KiB logical (4.1 KiB mapped, 7.9 KiB holes)"));
    assert!(before == fs::read(&path).unwrap());

    // Counts describe authenticated contents, not merely map-row headers.
    let hits: Vec<_> = before
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, f)| &f[..8] == b"TIDEFRM\0" && f[10..12] == [1, 0] && f[48..64] == huge.0)
        .map(|(i, _)| i * FRAME_BYTES + HEADER_BYTES)
        .collect();
    let [at] = hits[..] else {
        panic!("expected one huge-volume data frame")
    };
    let raw = fs::OpenOptions::new().write(true).open(&path).unwrap();
    raw.write_all_at(&[before[at] ^ 1], at as u64).unwrap();
    raw.sync_all().unwrap();
    drop(raw);
    let damaged = fs::read(&path).unwrap();
    for suffix in [&[][..], &["--json"][..]] {
        let out = cli(t.path(), &[&args[..], suffix].concat());
        let error = if suffix.is_empty() {
            assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
            String::from_utf8(out.stderr).unwrap()
        } else {
            status_refusal(out)
        };
        assert!(error.contains("DigestMismatch"), "{error}");
    }
    assert!(damaged == fs::read(&path).unwrap());
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn discover_labelled_members_without_claiming_recovery() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_member::{FreshMember, MemberIdentity, LABEL_AREA_BYTES};
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("one");
    let b = dir.path().join("two");
    let size = 2 * LABEL_AREA_BYTES + 4096;
    let first = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let second = MemberIdentity {
        pool: [0xcc; 16],
        member: [0xdd; 16],
    };
    // Both files have verified identity sectors but no published root.
    drop(FreshMember::create_new(&a, first, size).unwrap());
    let owner = FreshMember::create_new(&b, second, size).unwrap();
    let scan = || {
        cli(
            dir.path(),
            &[
                "pool",
                "scan",
                "--canonical",
                "--json",
                "--devices",
                "one",
                "two",
            ],
        )
    };
    let scan_refusal = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).expect("JSON scan refusal");
        let error = value["error"].as_str().unwrap();
        assert!(error.contains(reason), "{value}");
        assert_eq!(value, serde_json::json!({
            "ok": false, "command": "pool", "operation": "scan", "error": error,
        }));
    };
    scan_refusal(scan(), "MemberBusy");
    drop(owner);
    let before = fs::read(&b).unwrap();
    let labels = report(scan());
    assert_eq!(
        labels,
        serde_json::json!({"format":"canonical-member-append-only", "verification":"identity-labels-only", "devices":[
            {"path":"one", "pool_id":POOL, "member_id":MEMBER},
            {"path":"two", "pool_id":"cc".repeat(16), "member_id":"dd".repeat(16)}
        ]})
    );
    let status = cli(
        dir.path(),
        &[
            "pool",
            "status",
            POOL,
            "--devices",
            "one",
            "--canonical-member",
            MEMBER,
        ],
    );
    assert!(!status.status.success() && status.stdout.is_empty());
    assert!(String::from_utf8_lossy(&status.stderr).contains("NoPublishedRoot"));
    assert!(before == fs::read(&b).unwrap());
    // A report must not erase the identity of a good path in machine output.
    let opaque = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"not-utf8-\xff");
    fs::hard_link(&a, dir.path().join(opaque)).unwrap();
    let probe = |json: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.current_dir(dir.path())
            .args(["pool", "scan", "--canonical"]);
        if json {
            cmd.arg("--json");
        }
        cmd.args(["--devices", "one"]).arg(opaque).output().unwrap()
    };
    let text = probe(false);
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("roots not checked"));
    scan_refusal(probe(true), "non-UTF-8");
    // Neither conflicting valid sectors nor identical invalid ones identify this file.
    let mut other = [0; 4096];
    fs::File::open(&a)
        .unwrap()
        .read_exact_at(&mut other, 0)
        .unwrap();
    let raw = fs::OpenOptions::new().write(true).open(&b).unwrap();
    raw.write_all_at(&other, size - LABEL_AREA_BYTES).unwrap();
    let refused = || scan_refusal(scan(), "LabelMismatch");
    refused();
    // Two genuine matching labels from a larger member must not verify in
    // this file, even though their checksum and embedded IDs are correct.
    let larger = dir.path().join("larger");
    drop(FreshMember::create_new(&larger, second, size + 4096).unwrap());
    fs::File::open(&larger)
        .unwrap()
        .read_exact_at(&mut other, 0)
        .unwrap();
    for offset in [0, size - LABEL_AREA_BYTES] {
        raw.write_all_at(&other, offset).unwrap();
    }
    let wrong_size = fs::read(&b).unwrap();
    refused();
    assert!(wrong_size == fs::read(&b).unwrap());
    // Isolate checksum damage: start from a sector with the correct size.
    fs::File::open(&a)
        .unwrap()
        .read_exact_at(&mut other, 0)
        .unwrap();
    other[4095] ^= 1;
    for offset in [0, size - LABEL_AREA_BYTES] {
        raw.write_all_at(&other, offset).unwrap();
    }
    refused();
}

#[test]
#[ignore = "requires util-linux prlimit and TMPDIR on an admitted local filesystem"]
fn descriptor_repair_preserves_the_tip_and_refuses_unverified_sources() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::FRAME_BYTES as B;
    use tidefs_local_member::{
        DatasetId, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let size = 2 * LABEL_AREA_BYTES + 32 * B as u64;
    let mut pool = LocalPool::create_new(&path, id, size).unwrap();
    let mut genesis = [0; B];
    let odd = 2 * B;
    fs::File::open(&path)
        .unwrap()
        .read_exact_at(&mut genesis, odd as u64)
        .unwrap();
    let vol = DatasetId([0xcc; 16]);
    pool.create_volume(vol, 8192).unwrap();
    let tip = pool
        .write_volume(vol, 0, b"persisted-before-repair")
        .unwrap();
    drop(pool);
    let pristine = fs::read(&path).unwrap();
    let backup_even = (size - LABEL_AREA_BYTES) as usize + B;
    let digest = blake3::Hash::from_bytes(tip.digest).to_hex();
    let repair_command = |digest: &str, limit: Option<usize>, json: bool| {
        let cli = env!("CARGO_BIN_EXE_tidefsctl");
        let mut cmd = match limit {
            Some(n) => {
                // Let pwrite return EFBIG instead of losing the process to SIGXFSZ.
                let mut cmd = Command::new("sh");
                cmd.args(["-c", "trap '' XFSZ; exec prlimit \"$@\"", "sh"]);
                cmd.arg(format!("--fsize={n}:{n}")).arg("--").arg(cli);
                cmd
            }
            None => Command::new(cli),
        };
        cmd.current_dir(dir.path()).args([
            "pool",
            "repair",
            POOL,
            "--devices",
            "member",
            "--canonical-member",
            MEMBER,
            "--expected-root-digest",
            digest,
        ]);
        cmd.args(json.then_some("--json"));
        cmd
    };
    let status = |json: bool| {
        let mut args = vec![
            "pool",
            "status",
            POOL,
            "--devices",
            "member",
            "--canonical-member",
            MEMBER,
            "--expected-root-digest",
            digest.as_str(),
        ];
        if json {
            args.push("--json");
        }
        cli(dir.path(), &args)
    };
    let inspect = |expected: serde_json::Value, image: &[u8]| {
        let current = report(status(true));
        assert_eq!(current["root_digest"], digest.as_str());
        assert_eq!(
            current["root_copy_repair"], expected,
            "missing or incorrect repair assessment"
        );
        assert_eq!(current["root_copies_match"], expected["copies"] == 0);
        assert!(
            fs::read(&path).unwrap() == image,
            "status modified the member"
        );
    };
    let repair = |digest: &str| repair_command(digest, None, true).output().unwrap();
    let refused = |digest: &str, error: &str, expected: &[u8]| {
        let reason = repair_refusal(repair(digest));
        assert!(reason.contains(error), "{reason}");
        assert!(
            fs::read(&path).unwrap() == expected,
            "refused repair modified media"
        );
    };
    // Leave the predecessor's only good copy in primary and the tip's only good copy in backup.
    let mut damaged = pristine.clone();
    damaged[backup_even + 24] ^= 1;
    damaged[odd..odd + B].fill(0);
    fs::write(&path, &damaged).unwrap();
    let reader = MemberReader::open(&path, id).unwrap();
    inspect(
        serde_json::json!({"state":"copies-missing","copies":2}),
        &damaged,
    );
    refused(&digest, "MemberBusy", &damaged);
    drop(reader);
    let wrong = "00".repeat(32);
    refused(&wrong, "RootDigestMismatch", &damaged);
    let text = cli(
        dir.path(),
        &[
            "pool",
            "repair",
            POOL,
            "--devices",
            "member",
            "--canonical-member",
            MEMBER,
            "--expected-root-digest",
            &wrong,
        ],
    );
    assert_eq!(text.status.code(), Some(1));
    assert!(text.stdout.is_empty());
    let reason = String::from_utf8_lossy(&text.stderr);
    assert!(
        reason.starts_with("tidefsctl pool repair: ") && reason.contains("RootDigestMismatch"),
        "{reason}"
    );
    assert!(fs::read(&path).unwrap() == damaged);

    // A valid older primary in the middle of rotation is not a missing copy.
    let mut split = damaged.clone();
    split[odd..odd + B].copy_from_slice(&genesis);
    fs::write(&path, &split).unwrap();
    inspect(serde_json::json!({"state":"rotation-in-progress"}), &split);
    let text = status(false);
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("blocked by an interrupted rotation"));
    refused(&digest, "RootRotationInProgress", &split);

    // A surviving descriptor is not a repair source unless its data verifies.
    let mut corrupt = damaged.clone();
    let needle = b"persisted-before-repair";
    let pos = corrupt
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    corrupt[pos] ^= 1;
    fs::write(&path, &corrupt).unwrap();
    let error = status_refusal(status(true));
    assert!(error.contains("DigestMismatch"), "{error}");
    refused(&digest, "DigestMismatch", &corrupt);

    // First repair the tip's primary; Linux then refuses the predecessor's
    // backup write at the file-size limit. The failed command owes no receipt.
    fs::write(&path, &damaged).unwrap();
    let cut = repair_command(&digest, Some(backup_even), true).output().unwrap();
    let cut = repair_refusal(cut);
    let mut partial = damaged.clone();
    partial[odd..odd + B].copy_from_slice(&pristine[odd..odd + B]);
    assert!(
        fs::read(&path).unwrap() == partial,
        "interruption must preserve both source witnesses"
    );
    inspect(
        serde_json::json!({"state":"copies-missing","copies":1}),
        &partial,
    );
    let explain = |msg: &str, checked: usize| {
        assert!(
            msg.contains(&format!("generation {} ({digest})", tip.generation))
                && msg.contains(&format!("descriptor copies confirmed: {checked}"))
                && msg.contains("pool status")
                && msg.contains("File too large"),
            "{msg}"
        );
    };
    explain(&cut, 1);
    let retry = report(repair(&digest));
    assert_eq!(retry["repaired_root_copies"], 1);
    assert_eq!(retry["root_digest"], digest.as_str());
    assert!(fs::read(&path).unwrap() == pristine);

    // A short write can correct the only bad byte without completing the
    // sector write, sync or readback. Zero confirmed does not mean unchanged.
    let mut torn = pristine.clone();
    torn[odd + 24] ^= 1;
    fs::write(&path, &torn).unwrap();
    let short = repair_command(&digest, Some(odd + 64), true).output().unwrap();
    explain(&repair_refusal(short), 0);
    inspect(
        serde_json::json!({"state":"not-needed","copies":0}),
        &pristine,
    );
    fs::write(&path, &damaged).unwrap();
    for count in [2, 0] {
        let repaired = report(repair(&digest));
        assert_eq!(repaired["repaired_root_copies"], count);
        assert_eq!(repaired["root_digest"], digest.as_str());
        assert_eq!(repaired["generation"], tip.generation.get());
        assert!(
            fs::read(&path).unwrap() == pristine,
            "only the two bad copies may change"
        );
    }
    let on_full = |digest: &str, limit, json| {
        let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
        repair_command(digest, limit, json).stdout(full).output().unwrap()
    };
    let delivery_error = |output: Output| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("tidefsctl pool repair: failed to write stdout:"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        stderr.into_owned()
    };
    for json in [true, false] {
        fs::write(&path, &torn).unwrap();
        let completed = on_full(&digest, None, json);
        assert!(fs::read(&path).unwrap() == pristine, "only the bad descriptor may change");
        let error = delivery_error(completed);
        assert!(error.contains("Repaired 1 root descriptor") && error.contains(MEMBER), "{error}");
        assert!(error.contains(&format!("generation {} ({digest})", tip.generation)), "{error}");
        assert_eq!(report(repair(&digest))["repaired_root_copies"], 0);
    }
    fs::write(&path, &damaged).unwrap();
    let refusal = delivery_error(on_full(&wrong, None, true));
    assert!(refusal.contains("RootDigestMismatch") && !refusal.contains("Repaired"), "{refusal}");
    assert!(fs::read(&path).unwrap() == damaged);
    let incomplete = delivery_error(on_full(&digest, Some(backup_even), true));
    explain(&incomplete, 1);
    assert!(!incomplete.contains("Repaired"), "{incomplete}");
    assert!(fs::read(&path).unwrap() == partial);
    assert_eq!(report(repair(&digest))["repaired_root_copies"], 1);
    inspect(
        serde_json::json!({"state":"not-needed","copies":0}),
        &pristine,
    );
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_reports_retirement_without_authorizing_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let flags = ["--devices", "member", "--canonical-member", MEMBER];
    for (kind, id, witnessed, compressed) in [
        (
            "volume",
            "dd".repeat(16),
            true,
            &include_bytes!(
                "../../../crates/tidefs-local-member/tests/fixtures/retired-volume.img.zst"
            )[..],
        ),
        (
            "filesystem",
            "cc".repeat(16),
            true,
            &include_bytes!(
                "../../../crates/tidefs-local-member/tests/fixtures/retired-filesystem.img.zst"
            )[..],
        ),
        (
            "volume",
            "dd".repeat(16),
            false,
            &include_bytes!(
                "../../../crates/tidefs-local-member/tests/fixtures/retired-before-window.img.zst"
            )[..],
        ),
    ] {
        let image = zstd::bulk::decompress(compressed, 2228224).unwrap();
        fs::write(&path, &image).unwrap();
        let why = format!("{kind} {id} has a retirement record at generation 5");
        let status = cli(
            dir.path(),
            &[&["pool", "status", POOL][..], &flags, &["--json"]].concat(),
        );
        let status = report(status);

        if witnessed {
            assert_eq!(status["generation"], 5);
            assert_eq!(status["datasets"], serde_json::json!([]));
        } else {
            assert_eq!(status["generation"], 7);
            assert_eq!(status["datasets"].as_array().unwrap().len(), 1);
            assert_eq!(status["datasets"][0]["dataset_id"], "ee".repeat(16));
            assert_eq!(status["datasets"][0]["type"], "filesystem");
        }
        assert_eq!(
            status["retired_datasets"],
            serde_json::json!([{"dataset_id":id,"type":kind,"generation":5,"transition_observed":witnessed}])
        );
        let text = cli(
            dir.path(),
            &[&["pool", "status", POOL][..], &flags].concat(),
        );
        assert!(text.status.success());
        assert!(String::from_utf8_lossy(&text.stdout).contains(&format!(
            "retired {kind} {id} at generation 5 ({})",
            if witnessed {
                "transition observed"
            } else {
                "already present in oldest retained root"
            }
        )));
        assert!(fs::read(&path).unwrap() == image);
        let inspect = || {
            report(cli(
                dir.path(),
                &[&["pool", "status", POOL][..], &flags, &["--json"]].concat(),
            ))
        };
        let repair = |digest: &str| {
            cli(
                dir.path(),
                &[
                    &["pool", "repair", POOL][..],
                    &flags,
                    &["--expected-root-digest", digest, "--json"],
                ]
                .concat(),
            )
        };
        let digest = status["root_digest"].as_str().unwrap();
        const BLOCK: usize = 4096;
        let primary = (1 + status["generation"].as_u64().unwrap() as usize % 2) * BLOCK;
        let mut damaged = image.clone();
        damaged[primary..primary + BLOCK].fill(0);
        fs::write(&path, &damaged).unwrap();
        let stale = repair_refusal(repair(&"00".repeat(32)));
        assert!(stale.contains("RootDigestMismatch"), "{stale}");
        assert!(
            fs::read(&path).unwrap() == damaged,
            "stale repair changed the member"
        );
        let before = inspect();
        let receipt = report(repair(digest));
        assert_eq!(
            before["root_copy_repair"],
            serde_json::json!({"state":"copies-missing","copies":1})
        );
        assert_eq!(receipt["repaired_root_copies"], 1);
        assert_eq!(receipt["generation"], status["generation"]);
        assert_eq!(receipt["root_digest"], digest);
        assert!(
            fs::read(&path).unwrap() == image,
            "repair did more than restore the missing descriptor"
        );
        assert_eq!(inspect(), status);
        assert_eq!(
            status["root_copy_repair"],
            serde_json::json!({"state":"not-needed","copies":0})
        );
        assert_eq!(report(repair(digest))["repaired_root_copies"], 0);
        assert!(fs::read(&path).unwrap() == image);
        let target = format!("{POOL}/{id}");
        let mut create = vec![kind, "create", &target];
        if kind == "volume" {
            create.extend(["--size", "8192"])
        }
        create.extend(flags);
        create.push("--json");
        let reuse = cli(dir.path(), &create);
        assert!(!reuse.status.success());
        let error: Value = serde_json::from_slice(&reuse.stdout).unwrap();
        assert!(error["error"].as_str().unwrap().contains(&why), "{error}");
        assert!(
            fs::read(&path).unwrap() == image,
            "refused creation changed the member"
        );
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn repair_names_both_rotation_witnesses_without_replacing_either() {
    use tidefs_canonical_frame::FRAME_BYTES as B;
    use tidefs_local_member::LABEL_AREA_BYTES;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let older = zstd::bulk::decompress(
        include_bytes!("../../../crates/tidefs-local-member/tests/fixtures/retired-volume.img.zst"),
        2228224,
    )
    .unwrap();
    let later = zstd::bulk::decompress(
        include_bytes!(
            "../../../crates/tidefs-local-member/tests/fixtures/retired-before-window.img.zst"
        ),
        2228224,
    )
    .unwrap();
    let backup = later.len() - LABEL_AREA_BYTES as usize;
    for (parity, g) in [("even", 6usize), ("odd", 7)] {
        // Recreate the cut after the new backup was written but before its
        // primary. The other parity has just one valid copy, not a second plan.
        let mut cut = later.clone();
        let slot = (1 + g % 2) * B;
        let other = 3 * B - slot;
        cut[slot..slot + B].copy_from_slice(&older[slot..slot + B]);
        if g == 6 {
            cut[other..other + B].copy_from_slice(&older[other..other + B]);
        }
        cut[backup + other..backup + other + B].fill(0);
        fs::write(&path, &cut).unwrap();
        let flags = ["--devices", "member", "--canonical-member", MEMBER];
        let status = report(cli(
            t.path(),
            &[&["pool", "status", POOL][..], &flags, &["--json"]].concat(),
        ));
        assert_eq!(status["generation"], g);
        assert_eq!(
            status["root_copy_repair"],
            serde_json::json!({"state":"rotation-in-progress"})
        );
        assert_eq!(
            status["retired_datasets"],
            serde_json::json!([{"dataset_id":"dd".repeat(16),"type":"volume","generation":5,"transition_observed":g==6}])
        );
        let refused = cli(
            t.path(),
            &[
                &["pool", "repair", POOL][..],
                &flags,
                &[
                    "--expected-root-digest",
                    status["root_digest"].as_str().unwrap(),
                    "--json",
                ],
            ]
            .concat(),
        );
        let why = repair_refusal(refused);
        assert!(
            fs::read(&path).unwrap() == cut,
            "refusal changed the member"
        );
        assert!(why.contains(&format!("{parity} root pair is mid-rotation (primary: generation {}, backup: generation {g}); no descriptor copies repaired",g-2)),"{why}");
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_resize_keeps_the_verified_root_on_stdout_failure() {
    use std::process::Stdio;
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let id = MemberIdentity { pool: [0xaa; 16], member: [0xbb; 16] };
    let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 40 * 4096).unwrap();
    pool.create_volume(DatasetId([0xdd; 16]), 8192).unwrap();
    drop(pool);
    let target = format!("{POOL}/{}", "dd".repeat(16));
    let flags = ["--devices", "member", "--canonical-member", MEMBER];
    let status = || report(cli(dir.path(), &[&["pool", "status", POOL, "--json"][..], &flags].concat()));
    let resize = |capacity: &str, digest: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.current_dir(dir.path())
            .args(["volume", "resize", &target, "--size", capacity, "--units", "raw", "--expected-root-digest", digest])
            .args(flags);
        cmd
    };
    let on_full = |cmd: &mut Command| {
        let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
        cmd.stdout(Stdio::from(full)).output().unwrap()
    };
    let check = |output: Output, selected: &Value| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(&target) && stderr.contains(MEMBER), "{stderr}");
        assert!(stderr.contains("16384") && stderr.contains(selected["root_digest"].as_str().unwrap()), "{stderr}");
        assert!(stderr.contains(&format!("generation {}", selected["generation"])), "{stderr}");
        assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");
    };

    let before = status();
    let old = before["root_digest"].as_str().unwrap();
    let grown = on_full(resize("16384", old).arg("--json"));
    let selected = status();
    assert_eq!(selected["datasets"][0]["volume_capacity_bytes"], 16384);
    assert!(selected["generation"].as_u64().unwrap() > before["generation"].as_u64().unwrap());
    assert_ne!(selected["root_digest"], old);
    check(grown, &selected);

    let settled = fs::read(&path).unwrap();
    let digest = selected["root_digest"].as_str().unwrap();
    check(on_full(&mut resize("16384", digest)), &selected);
    let replay = report(resize("16384", digest).arg("--json").output().unwrap());
    assert_eq!(replay["volume_capacity_bytes"], 16384);
    assert_eq!(replay["root_digest"], digest);
    assert_eq!(replay["generation"], selected["generation"]);
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let refused = resize("20480", old).arg("--json").output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let refusal: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    let reason = refusal["error"].as_str().unwrap();
    assert!(reason.contains("RootDigestMismatch"), "{refusal}");
    let refused = on_full(resize("20480", old).arg("--json"));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(&format!("tidefsctl volume resize: {reason}")), "{stderr}");
    assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");
    assert!(!stderr.contains("verified member"), "{stderr}");
    assert_eq!(fs::read(&path).unwrap(), settled);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn resize_can_confirm_but_not_change_a_live_volume_beside_a_retirement() {
    use tidefs_canonical_frame::FRAME_BYTES as B;
    use tidefs_local_member::{MemberIdentity, MemberReader};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let mut image=zstd::bulk::decompress(include_bytes!("../../../crates/tidefs-local-member/tests/fixtures/live-volume-with-retirement.img.zst"),2293760).unwrap();
    // Leave only one valid copy of the retirement tip: even a descriptor repair
    // would be an observable write for this otherwise unchanged request.
    image[2 * B..3 * B].fill(0);
    fs::write(&path, &image).unwrap();
    let pool = "07".repeat(16);
    let member = "08".repeat(16);
    let live = "04".repeat(16);
    let retired = "06".repeat(16);
    let status = report(cli(
        t.path(),
        &[
            "pool",
            "status",
            &pool,
            "--canonical-member",
            &member,
            "--devices",
            "member",
            "--json",
        ],
    ));
    let digest = status["root_digest"].as_str().unwrap();
    let generation = status["generation"].as_u64().unwrap();
    assert_eq!(generation, 7);
    let resize = |id: &str, capacity: u64, floor: u64, digest: &str| {
        let before = fs::read(&path).unwrap();
        let output = cli(
            t.path(),
            &[
                "volume",
                "resize",
                &format!("{pool}/{id}"),
                "--size",
                &capacity.to_string(),
                "--minimum-generation",
                &floor.to_string(),
                "--expected-root-digest",
                digest,
                "--canonical-member",
                &member,
                "--devices",
                "member",
                "--json",
            ],
        );
        let row: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(row["ok"], output.status.success());
        assert!(
            fs::read(&path).unwrap() == before,
            "resize changed member bytes"
        );
        row
    };
    let same = resize(&live, 16384, generation, digest);
    assert_eq!(same["ok"], true, "{same}");
    assert_eq!(same["generation"], generation);
    assert_eq!(same["root_digest"], digest);
    assert_eq!(same["volume_capacity_bytes"], 16384);
    let refusal = |response: Value, why: &str| {
        assert!(
            response["ok"] == false && response["error"].as_str().is_some_and(|s| s.contains(why)),
            "{response}"
        )
    };
    refusal(resize(&live, 20480, generation, digest), &retired);
    refusal(resize(&retired, 16384, generation, digest), &retired);
    refusal(
        resize(&live, 16384, generation, &"00".repeat(32)),
        "RootDigestMismatch",
    );
    refusal(
        resize(&live, 16384, generation + 1, digest),
        "RootBelowFloor",
    );
    let _shared = MemberReader::open(
        &path,
        MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        },
    )
    .unwrap();
    refusal(resize(&live, 16384, generation, digest), "MemberBusy");
    drop(_shared);
    // Knowing the catalog capacity alone is not a receipt for a verified root.
    let at = image.windows(512).position(|w| w == [0x5a; 512]).unwrap();
    image[at] ^= 1;
    fs::write(&path, &image).unwrap();
    refusal(resize(&live, 16384, generation, digest), "DigestMismatch");
}

#[test]
#[ignore = "requires util-linux prlimit and TMPDIR on an admitted local filesystem"]
fn offline_dataset_change_names_the_confirmed_takeover_after_a_cut() {
    use tidefs_local_member::LABEL_AREA_BYTES;
    for (kind, operation) in [
        ("filesystem", "create"),
        ("volume", "create"),
        ("volume", "resize"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let flags = [
            "--devices",
            "member",
            "--canonical-member",
            MEMBER,
            "--json",
        ];
        let run = |args: &[&str]| cli(dir.path(), &[args, &flags].concat());
        let size = 2 * LABEL_AREA_BYTES + 32 * 4096;
        let seed = report(run(&[
            "pool",
            "create",
            POOL,
            "--member-bytes",
            &size.to_string(),
            "--file-devices",
        ]));
        let dataset = format!("{POOL}/{}", "dd".repeat(16));
        let before = if operation == "resize" {
            report(run(&["volume", "create", &dataset, "--size", "8192"]))
        } else {
            seed
        };
        let g = before["generation"].as_u64().unwrap();
        let old = before["root_digest"].as_str().unwrap();
        assert_eq!(g % 2, 1);
        let mut args = vec![kind, operation, &dataset];
        if kind == "volume" {
            args.extend(["--size", "16384"]);
        }
        let cut = |limit: u64| {
            let out = Command::new("sh")
                .current_dir(dir.path())
                .args(["-c", "trap '' XFSZ; exec prlimit \"$@\"", "sh"])
                .arg(format!("--fsize={limit}:{limit}"))
                .arg("--")
                .arg(env!("CARGO_BIN_EXE_tidefsctl"))
                .args(&args)
                .args(flags)
                .args(["--expected-root-digest", old])
                .output()
                .unwrap();
            assert!(!out.status.success());
            let row: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(row["ok"], false);
            assert!(row.get("generation").is_none() && row.get("root_digest").is_none());
            row["error"].as_str().unwrap().to_owned()
        };
        let backup = size - LABEL_AREA_BYTES;
        let original = fs::read(&path).unwrap();
        // First cut denies the even takeover descriptor itself. No progress to report.
        let early = cut(backup + 4096);
        assert!(
            early.contains("File too large") && !early.contains("writer takeover confirmed"),
            "{early}"
        );
        assert!(fs::read(&path).unwrap() == original);
        // Now let the even takeover finish, but deny the following odd edit descriptor.
        let late = cut(backup + 8192);
        let status = report(run(&["pool", "status", POOL]));
        assert_eq!(status["generation"], g + 1);
        let pin = status["root_digest"].as_str().unwrap();
        assert_ne!(pin, old);
        assert!(
            late.contains(&format!(
                "writer takeover confirmed at generation {} ({pin})",
                g + 1
            )) && late.contains("dataset change not confirmed")
                && late.contains("File too large")
                && late.contains("inspect the member before retrying"),
            "{kind} {operation}: {late}"
        );
        if operation == "resize" {
            assert_eq!(status["datasets"][0]["volume_capacity_bytes"], 8192);
        } else {
            assert_eq!(status["datasets"], serde_json::json!([]));
        }
        let cut_image = fs::read(&path).unwrap();
        let retry = |pin: &str| run(&[&args[..], &["--expected-root-digest", pin]].concat());
        let stale = retry(old);
        assert!(!stale.status.success());
        let err: Value = serde_json::from_slice(&stale.stdout).unwrap();
        assert!(err["error"]
            .as_str()
            .unwrap()
            .contains("RootDigestMismatch"));
        assert!(fs::read(&path).unwrap() == cut_image);
        let done = report(retry(pin));
        let after = report(run(&["pool", "status", POOL]));
        assert_eq!(done["generation"], g + 3);
        assert_eq!(done["root_digest"], after["root_digest"]);
        assert_eq!(after["datasets"][0]["type"], kind);
        if kind == "volume" {
            assert_eq!(after["datasets"][0]["volume_capacity_bytes"], 16384);
        }
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn reclaimable_is_a_creation_choice_not_an_offline_space_grant() {
    let t = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(t.path(), args);
    let plain = [
        "pool",
        "create",
        POOL,
        "--devices",
        "plain",
        "--file-devices",
        "--canonical-member",
        MEMBER,
        "--member-bytes",
        "4194304",
        "--json",
    ];
    assert_eq!(
        report(run(&plain))["format"],
        "canonical-member-append-only"
    );
    let bad = run(&[
        "pool",
        "create",
        "other",
        "--file-devices",
        "--devices",
        "uncreated",
        "--reclaimable",
    ]);
    assert!(!bad.status.success() && !t.path().join("uncreated").exists());
    let flags = [
        "--devices",
        "reusable",
        "--canonical-member",
        MEMBER,
        "--json",
    ];
    let with = |args: &[&str]| report(run(&[args, &flags].concat()));
    let fmt = "canonical-member-reclaimable";
    let c = with(&[
        "pool",
        "create",
        POOL,
        "--member-bytes",
        "4194304",
        "--file-devices",
        "--reclaimable",
    ]);
    assert_eq!(c["format"], fmt);
    let mixed = report(run(&[
        "pool",
        "scan",
        "--canonical",
        "--json",
        "--devices",
        "plain",
        "reusable",
    ]));
    assert_eq!(mixed["format"], Value::Null);
    assert_eq!(
        mixed["devices"][0]["format"],
        "canonical-member-append-only"
    );
    assert_eq!(mixed["devices"][1]["format"], fmt);
    let target = format!("{POOL}/{}", "cc".repeat(16));
    let made = with(&["volume", "create", &target, "--size", "8192"]);
    assert_eq!(made["format"], fmt);
    let digest = made["root_digest"].as_str().unwrap();
    let rep = with(&["pool", "repair", POOL, "--expected-root-digest", digest]);
    assert_eq!(rep["format"], fmt);
    assert_eq!(rep["root_digest"], digest);
    let resized = with(&["volume", "resize", &target, "--size", "12288"]);
    assert_eq!(resized["format"], fmt);
    let st = with(&["pool", "status", POOL]);
    assert_eq!(st["format"], fmt);
    assert_eq!(st["root_digest"], resized["root_digest"]);
    // Same geometry and identity, two individually valid sectors. A mixed pair
    // is not a reclaimable member, nor an excuse to fall back to append-only.
    let mut image = fs::read(t.path().join("reusable")).unwrap();
    let original = fs::read(t.path().join("plain")).unwrap();
    image[..4096].copy_from_slice(&original[..4096]);
    let torn = t.path().join("split");
    fs::write(&torn, &image).unwrap();
    for args in [
        vec!["pool", "scan", "--canonical", "--devices", "split"],
        vec![
            "pool",
            "status",
            POOL,
            "--canonical-member",
            MEMBER,
            "--devices",
            "split",
        ],
    ] {
        let output = run(&args);
        assert!(
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr).contains("LabelMismatch")
        );
    }
    assert_eq!(fs::read(torn).unwrap(), image);
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_integrity_checks_the_predecessor_and_reports_degraded_mirrors() {
    use tidefs_canonical_frame::{DatasetId, FRAME_BYTES};
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let volume = DatasetId([4; 16]);
    let size = 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64;
    let mut pool = LocalPool::create_new(&path, id, size).unwrap();
    pool.create_volume(volume, 8192).unwrap();
    let marker = b"payload retained only by the predecessor";
    let mut data = [0x41; 4096];
    data[..marker.len()].copy_from_slice(marker);
    let prior = pool.write_volume(volume, 0, &data).unwrap();
    let tip = pool.write_volume(volume, 0, &[0x42; 4096]).unwrap();
    drop(pool);
    let args = [
        "pool",
        "integrity-check",
        POOL,
        "--canonical-member",
        MEMBER,
        "--devices",
        "member",
        "--json",
    ];
    let run = |extra: &[&str]| cli(t.path(), &[&args[..], extra].concat());
    let text_args = &args[..args.len() - 1];
    let run_full = |args: &[&str], extra: &[&str]| {
        let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .current_dir(t.path()).args(args).args(extra)
            .stdout(std::process::Stdio::from(full)).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("failed to write stdout:") && stderr.contains("No space left on device"), "{stderr}");
        stderr
    };
    let clean = fs::read(&path).unwrap();
    let digest = blake3::Hash::from_bytes(tip.digest).to_hex();
    let g = tip.generation.get().to_string();
    let result = report(run(&[
        "--minimum-generation",
        &g,
        "--expected-root-digest",
        digest.as_str(),
    ]));
    assert_eq!(result["generation"], tip.generation.get());
    assert_eq!(result["root_digest"], digest.as_str());
    assert_eq!(result["pass"], true);
    assert_eq!(result["missing_root_copies"], 0);
    let fence = ["--minimum-generation", &g, "--expected-root-digest", digest.as_str()];
    let passed = run_full(&args, &fence);
    let verified = format!("Canonical Pool {POOL} member {MEMBER} verified at generation {g} ({digest})");
    assert!(passed.contains(&verified) && passed.contains("root descriptor copies agree"), "{passed}");
    let verified_text = format!("Verified retained data at generation {g} ({digest}) on member {MEMBER}");
    let assert_text_findings = |extra: &[&str], copies: &str, code| {
        let out = cli(t.path(), &[text_args, extra].concat());
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{verified_text}\n{copies}\n"));
        let blocked = run_full(text_args, extra);
        assert!(blocked.contains(&verified_text) && blocked.contains(copies), "{blocked}");
        assert!(!blocked.contains("panicked"), "{blocked}");
    };
    assert_text_findings(&fence, "Root descriptor copies agree", 0);
    let refusal = |out: Output| {
        assert!(!out.status.success(), "{out:?}");
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["pass"], false);
        result
    };
    let wrong = blake3::Hash::from_bytes(prior.digest).to_hex();
    let invalid = refusal(run(&["--expected-root-digest", wrong.as_str()]));
    assert!(invalid["error"]
        .as_str()
        .unwrap()
        .contains("RootDigestMismatch"));
    assert!(invalid.get("root_digest").is_none());
    let wrong = ["--expected-root-digest", wrong.as_str()];
    let refused = run_full(&args, &wrong);
    assert!(refused.contains("RootDigestMismatch") && !refused.contains(&verified), "{refused}");
    let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    let refused = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .current_dir(t.path()).args(text_args).args(wrong)
        .stdout(std::process::Stdio::from(full)).output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("RootDigestMismatch") && !stderr.contains(&verified_text), "{stderr}");
    assert!(!run(&["--max-bytes", "4096"]).status.success());
    assert_eq!(fs::read(&path).unwrap(), clean);

    let mut damaged = clean.clone();
    let at =
        (size - LABEL_AREA_BYTES) as usize + (1 + tip.generation.get() as usize % 2) * FRAME_BYTES;
    damaged[at..at + FRAME_BYTES].fill(0);
    fs::write(&path, &damaged).unwrap();
    let result = refusal(run(&[]));
    assert_eq!(result["root_digest"], digest.as_str());
    assert_eq!(result["missing_root_copies"], 1);
    let degraded = run_full(&args, &[]);
    assert!(degraded.contains(&verified) && degraded.contains("root descriptor copies missing: 1"), "{degraded}");
    assert_text_findings(&[], "Root descriptor copies missing: 1", 1);
    assert_eq!(fs::read(&path).unwrap(), damaged);

    let mut damaged = clean.clone();
    let mut matches = clean
        .windows(marker.len())
        .enumerate()
        .filter(|(_, s)| *s == marker);
    let at = matches.next().unwrap().0;
    assert!(matches.next().is_none());
    damaged[at] ^= 1;
    fs::write(&path, &damaged).unwrap();
    let result = refusal(run(&[]));
    assert!(result["error"].as_str().unwrap().contains("DigestMismatch"));
    assert!(result.get("generation").is_none());
    assert_eq!(fs::read(&path).unwrap(), damaged);
    fs::write(&path, &clean).unwrap();
    assert_eq!(report(run(&[]))["root_digest"], digest.as_str());
    assert_eq!(fs::read(&path).unwrap(), clean);
}
