// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "block-volume"))]

use std::process::{Command, Output};

fn list(script: &str) -> Output {
    Command::new("unshare")
        .args(["--mount", "--propagation", "private", "sh", "-ec", script, "sh"])
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .output()
        .unwrap()
}

const FIXTURE: &str = r#"
set -eu
mount -t tmpfs -o size=1m,mode=0755 fake-dev /dev
mount -t tmpfs -o size=1m,mode=0755 fake-sys /sys/block
mkdir -p /sys/block/ublkb7/queue
printf 17 > /sys/block/ublkb7/diskseq
printf 240:7 > /sys/block/ublkb7/dev
printf 2048 > /sys/block/ublkb7/size
printf 4096 > /sys/block/ublkb7/queue/logical_block_size
mknod /dev/ublkb7 b 240 7
mknod /dev/ublkb07 b 240 7
ln -s ublkb7 /sys/block/ublkb07
: > /dev/ublkb9
: > /dev/ublkb7p1
"#;

#[test]
#[ignore = "requires Linux mount and mknod permissions"]
fn block_list_reports_only_verified_whole_disks() {
    let output = list(&format!("{FIXTURE}\nexec \"$1\" block list"));
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "/dev/ublkb7  size=1 MiB\n",
    );
}

#[test]
#[ignore = "requires Linux mount and mknod permissions"]
fn block_list_refuses_a_stable_malformed_inventory_row() {
    let output = list(&format!(
        "{FIXTURE}\nmkdir -p /sys/block/ublkb8/queue\nprintf 18 > /sys/block/ublkb8/diskseq\nprintf 240:8 > /sys/block/ublkb8/dev\nprintf invalid > /sys/block/ublkb8/size\nmknod /dev/ublkb8 b 240 8\nexec \"$1\" block list"
    ));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("tidefsctl block list: enumerate ublk devices"), "{output:?}");
    assert!(error.contains("/sys/block/ublkb8/size"), "{output:?}");
}

#[test]
#[ignore = "requires Linux mount and mknod permissions"]
fn block_list_keeps_capacity_larger_than_u64_exact() {
    let output = list(&format!(
        "{FIXTURE}\nprintf 36028797018963968 > /sys/block/ublkb7/size\nexec \"$1\" block ls --units raw"
    ));
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "/dev/ublkb7  size=18446744073709551616\n");
}

#[test]
#[ignore = "requires /dev/full and Linux mount and mknod permissions"]
fn block_list_reports_stdout_failure_for_empty_and_populated_inventory() {
    let output = list(&format!(
        "exec 3>/dev/full\n{FIXTURE}\nexec \"$1\" block list >&3"
    ));
    assert_stdout_failure(output);

    let output = list("exec 3>/dev/full\nmount -t tmpfs -o size=1m empty-sys /sys/block\nexec \"$1\" block list >&3");
    assert_stdout_failure(output);
}

fn assert_stdout_failure(output: Output) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.starts_with("tidefsctl block list: write ublk inventory to stdout:"), "{error}");
    assert!(!error.contains("panicked"), "{error}");
}
