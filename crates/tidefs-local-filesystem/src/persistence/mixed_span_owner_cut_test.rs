// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tidefs_local_object_store::replacement_cut_fixture::{self, Boundary};

const UNIT: usize = 4096;
const CUT_DIR: &str = "TIDEFS_TEST_MIXED_OWNER_CUT_DIR";
const CUT_POINT: &str = "TIDEFS_TEST_MIXED_OWNER_CUT_POINT";
const CASES: [(&str, Boundary); 3] = [
    ("prefix", Boundary::PrefixVerified),
    ("first", Boundary::BeforeFirstNormal),
    ("second", Boundary::BeforeSecondNormal),
];

fn original() -> Vec<u8> {
    (1..=32).flat_map(|byte| std::iter::repeat_n(byte, UNIT)).collect()
}

fn open(dir: &Path, policy: RecoveryPolicy) -> Result<LocalFileSystem> {
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        dir, &[dir.join("member.img")], "tidefs", Default::default(), StoreOptions::default(),
        RootAuthenticationKey::demo_key(), policy,
    )?;
    fs.stop_background_scheduler();
    Ok(fs)
}

fn cut_owner(dir: &Path, boundary: Boundary) {
    File::create_new(dir.join("member.img")).unwrap().set_len(64 << 20).unwrap();
    let auth = RootAuthenticationKey::demo_key();
    let mut fs = open(dir, RecoveryPolicy::default()).unwrap();
    fs.create_file("/data", 0o640).unwrap();
    fs.write_file("/data", 0, &original()).unwrap();
    fs.create_file("/guard", 0o640).unwrap();
    fs.write_file("/guard", 0, b"unrelated").unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("before").unwrap();
    fs.sync_all().unwrap();
    let keys = fs.object_keyspace();
    let inode = fs.stat("/data").unwrap().inode_id;
    let mut state = fs.filesystem.state.clone();
    let runtime = &mut fs.store;
    let captured = runtime.capture_filesystem_root_replacement(ROOT_DATASET_ID).unwrap();
    let mut grant = ReplacementCommitCredit {
        read: ReplacementReadCredit { reads: 128, bytes: 1 << 20 },
        writes: 5, write_bytes: 256 << 10, data_barriers: 3,
    };
    let (root, prior) = read_inline_predecessor(runtime, &captured, auth, &mut grant.read).unwrap().unwrap();
    let initial = runtime.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap();
    assert_eq!(runtime.dataset_root(ROOT_DATASET_ID), Some(&PoolRuntime::dataset_root_reference(
        ROOT_DATASET_ID, DatasetRootKind::Filesystem, root.generation, &initial,
    )));
    std::fs::write(dir.join("old.root"), initial).unwrap();
    let slots = replacement_cut_fixture::slots(&File::open(dir.join("member.img")).unwrap()).unwrap();
    assert_eq!(slots[0], slots[1]);
    assert_eq!(slots[0], slots[2]);
    std::fs::write(dir.join("selector.old"), slots[0]).unwrap();

    let before = &state.inodes[&inode];
    let rows = prior.manifest.content_entries(before, state.committed_inode_keys[&inode], keys).unwrap();
    let retained = mixed_span_trial::plan_dense_source(runtime.pool(), keys, before, rows, &mut grant.read)
        .unwrap().unwrap();
    state.generation += 1;
    let next = std::sync::Arc::make_mut(&mut state.inodes).get_mut(&inode).unwrap();
    next.data_version += 1;
    let next = next.clone();
    state.dirty_inodes.insert(inode);
    state.dirty_content.insert(inode);
    let tx = next_mounted_commit_transaction_id(state.generation, &root.summary()).unwrap();
    let leaf = encode_content_chunk(&next, 0, &vec![0xd6; UNIT], &ContentCompressionPolicy::off()).unwrap();
    let encode = |birth| mixed_span_trial::encode_candidate(keys, &next, &retained, birth);
    let armed = dir.join("held");
    replacement_cut_fixture::arm(boundary, move || {
        File::create_new(armed).unwrap().write_all(b"reached\n").unwrap();
        // The parent owns this child and kills it here. Timeout is failure,
        // never permission to resume I/O.
        std::thread::park_timeout(Duration::from_secs(30));
        panic!("cut parent did not stop the owner");
    });
    let result = runtime.select_filesystem_replacement_with_mapping(
        &captured, (keys.content_chunk(inode, next.data_version, 0), &leaf),
        (keys.content(inode, next.data_version), mixed_span_trial::POINTER_LEN), &mut grant,
        |birth| encode(birth).0,
        |pool, birth, pointer, reader| -> Result<_> {
            let (_, map) = encode(birth);
            let (key, rows) = mixed_span_trial::planned_rows(pool, keys, &next, pointer, &map, &leaf, birth, reader)?.unwrap();
            let (draft, mut entries) = stage_state_with_planned_content_inner(pool, &state,
                TransactionIdentity::VacantRingSuccessor(tx), auth, Some(&prior), None, false,
                &[(inode, &rows)], true)?.unwrap();
            let signed = encode_root_commit(&draft.signed);
            std::fs::write(dir.join("next.root"), &signed).unwrap();
            entries.push((key, map));
            Ok(Some((draft.signed.generation, signed, entries)))
        },
    );
    panic!("owner escaped its cut: {result:?}");
}

struct CutChild(Child);
impl Drop for CutChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn image_digest(path: &Path) -> blake3::Hash {
    let mut input = BufReader::with_capacity(64 << 10, File::open(path).unwrap());
    let mut hash = blake3::Hasher::new();
    loop {
        let bytes = input.fill_buf().unwrap();
        if bytes.is_empty() { return hash.finalize(); }
        hash.update(bytes);
        let len = bytes.len();
        input.consume(len);
    }
}

#[test]
fn mixed_span_owner_loss_reopens_exact_choice() {
    if let Some(dir) = std::env::var_os(CUT_DIR) {
        let point = std::env::var(CUT_POINT).unwrap();
        let boundary = CASES.iter().find(|(name, _)| *name == point).unwrap().1;
        cut_owner(Path::new(&dir), boundary);
        unreachable!();
    }
    let test = concat!(module_path!(), "::mixed_span_owner_loss_reopens_exact_choice");
    // libtest omits the crate name from its exact filter.
    let name = test.split_once("::").unwrap().1;
    for (point, boundary) in CASES {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let output = File::create_new(path.join("child.log")).unwrap();
        let mut child = CutChild(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CUT_DIR, path).env(CUT_POINT, point)
            .stdout(Stdio::from(output.try_clone().unwrap())).stderr(Stdio::from(output))
            .spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(15);
        while !path.join("held").exists() {
            assert!(child.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "{point}: child missed the cut: {}", std::fs::read_to_string(path.join("child.log")).unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        child.0.kill().unwrap();
        assert_eq!(child.0.wait().unwrap().signal(), Some(9));
        let member = path.join("member.img");
        let slots = replacement_cut_fixture::slots(&File::open(&member).unwrap()).unwrap();
        let old = std::fs::read(path.join("selector.old")).unwrap();
        let next_selected = boundary == Boundary::BeforeSecondNormal;
        let old_generation = u64::from_le_bytes(old[..8].try_into().unwrap());
        if boundary != Boundary::PrefixVerified {
            let successor = &slots[2];
            let generation = u64::from_le_bytes(successor[..8].try_into().unwrap());
            assert_eq!(generation, old_generation + 1);
            let first = (generation & 1) as usize;
            assert_eq!(slots[first ^ 1].as_slice(), old);
            assert_eq!(slots[first].as_slice(), if next_selected { successor.as_slice() } else { &old });
        } else {
            assert!(slots.iter().all(|slot| slot.as_slice() == old));
        }
        let signed = std::fs::read(path.join(if next_selected { "next.root" } else { "old.root" })).unwrap();
        let reference = PoolRuntime::dataset_root_reference(ROOT_DATASET_ID, DatasetRootKind::Filesystem,
            decode_root_commit(&signed).unwrap().generation, &signed);
        let before = image_digest(&member);
        let mut fs = open(path, RecoveryPolicy::ReadOnly).unwrap();
        assert_eq!(fs.store.dataset_root(ROOT_DATASET_ID), Some(&reference));
        assert_eq!(fs.store.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), signed);
        let mut expected = original();
        if next_selected { expected[UNIT..2 * UNIT].fill(0xd6); }
        assert_eq!(fs.read_file("/data").unwrap(), expected);
        if next_selected {
            // Ordinary mutation first decodes the selected predecessor.
            // Read-only mixed inspection is not that decoder.
            let inode = fs.stat("/data").unwrap();
            assert!(matches!(fs.mounted_content_reader().read_patch_predecessor(inode.inode_id, &inode),
                Err(FileSystemError::Decode {
                    object: "local filesystem content", reason: "magic bytes do not match",
                })));
            eprintln!("mixed writable reopen: ordinary patch decoder cannot consume selected mixed predecessor");
        }
        assert_eq!(fs.read_file("/guard").unwrap(), b"unrelated");
        assert_eq!(fs.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original());
        assert_eq!(fs.extract_snapshot_file_from_open_pool("before", "/guard").unwrap(), b"unrelated");
        drop(fs);
        assert_eq!(image_digest(&member), before);
        check_writable_reopen(path, next_selected, reference, &old);
        eprintln!("mixed owner cut: {point} old={old_generation} normals={}/{} witness={} selected={}",
            u64::from_le_bytes(slots[0][..8].try_into().unwrap()),
            u64::from_le_bytes(slots[1][..8].try_into().unwrap()),
            u64::from_le_bytes(slots[2][..8].try_into().unwrap()),
            if next_selected { "successor" } else { "predecessor" });
    }
}

fn check_writable_reopen(
    dir: &Path, next_selected: bool, reference: tidefs_pool_runtime::DatasetRootRef, old: &[u8],
) {
    let member = dir.join("member.img");
    let before = image_digest(&member);
    let fs = open(dir, RecoveryPolicy::default());
    if next_selected {
        let error = match fs {
            Ok(_) => panic!("selected mixed root opened writable"),
            Err(error) => error,
        };
        let image_unchanged = image_digest(&member) == before;
        eprintln!("mixed writable reopen: selected refused: {error}; same_image={image_unchanged}");
        assert!(matches!(error, FileSystemError::CorruptState {
            reason: "mixed span trial requires read-only root dataset",
        }));
        assert!(image_unchanged, "writable refusal mutated the member");
        return;
    }
    let mut fs = fs.unwrap();
    assert_eq!(fs.store.dataset_root(ROOT_DATASET_ID), Some(&reference));
    let slots = replacement_cut_fixture::slots(&File::open(&member).unwrap()).unwrap();
    assert!(slots[..2].iter().all(|slot| slot.as_slice() == old));
    let witness_before_write = u64::from_le_bytes(slots[2][..8].try_into().unwrap());
    assert_eq!(fs.read_file("/data").unwrap(), original());
    let mut expected = original();
    expected[2 * UNIT..3 * UNIT].fill(0xae);
    // Use the ordinary overwrite path. An abandoned mixed object may already
    // claim the natural next content version.
    fs.write_file("/data", (2 * UNIT) as u64, &vec![0xae; UNIT]).unwrap();
    fs.sync_all().unwrap();
    let selected = *fs.store.dataset_root(ROOT_DATASET_ID).unwrap();
    assert_ne!(selected, reference);
    let slots = replacement_cut_fixture::slots(&File::open(&member).unwrap()).unwrap();
    assert_eq!(slots[0], slots[1]);
    assert_eq!(slots[0], slots[2]);
    assert_ne!(slots[0].as_slice(), old);
    drop(fs);
    let mut fs = open(dir, RecoveryPolicy::ReadOnly).unwrap();
    assert_eq!(fs.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
    assert_eq!(fs.read_file("/data").unwrap(), expected);
    assert_eq!(fs.read_file("/guard").unwrap(), b"unrelated");
    assert_eq!(fs.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original());
    eprintln!("mixed writable reopen: predecessor and ordinary overwrite reopened exact; witness before write={witness_before_write}");
}
