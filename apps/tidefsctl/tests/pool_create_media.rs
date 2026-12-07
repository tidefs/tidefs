// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Command, Output};

const MEMBER_BYTES: u64 = 128 << 20;
const UNUSED_OFFSETS: [u64; 2] = [1 << 20, MEMBER_BYTES - 1_048_576];
const OLD_DATA: [u8; 4096] = [0xa7; 4096];

fn member(path: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    file.set_len(MEMBER_BYTES).unwrap();
    for offset in UNUSED_OFFSETS {
        file.write_all_at(&OLD_DATA, offset).unwrap();
    }
    file
}

fn create(name: &str, members: &[&Path], zero: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command.args([
        "pool",
        "create",
        name,
        "--no-mount",
        "--file-devices",
        "--json",
    ]);
    if zero {
        command.arg("--zero");
    }
    command.arg("--devices").args(members).output().unwrap()
}

fn assert_unused(file: &File, expected: &[u8; OLD_DATA.len()]) {
    for offset in UNUSED_OFFSETS {
        let mut actual = [0; OLD_DATA.len()];
        file.read_exact_at(&mut actual, offset).unwrap();
        assert_eq!(&actual[..], &expected[..], "unused bytes at {offset}");
    }
}

#[test]
fn create_preserves_unused_media_unless_zero_is_requested() {
    let dir = tempfile::tempdir().unwrap();
    let untouched = dir.path().join("untouched.img");
    let zeroed = dir.path().join("zeroed.img");
    let untouched_file = member(&untouched);
    let zeroed_file = member(&zeroed);

    let normal = create("normal", &[&untouched], false);
    assert!(normal.status.success(), "{normal:?}");
    assert_unused(&untouched_file, &OLD_DATA);
    let retry = create("normal", &[&untouched], false);
    assert!(retry.status.success(), "{retry:?}");
    assert_unused(&untouched_file, &OLD_DATA);

    // A conflicting member must be noticed before the first member is wiped.
    let refused = create("refused", &[&zeroed, &untouched], true);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("already have TideFS labels"),
        "{refused:?}"
    );
    assert_unused(&untouched_file, &OLD_DATA);
    assert_unused(&zeroed_file, &OLD_DATA);

    let explicit = create("zeroed", &[&zeroed], true);
    assert!(explicit.status.success(), "{explicit:?}");
    assert_unused(&zeroed_file, &[0; OLD_DATA.len()]);
}
