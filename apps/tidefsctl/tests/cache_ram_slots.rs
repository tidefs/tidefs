// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::process::Command;

#[test]
#[ignore = "requires /dev/full, root, and Linux mount namespace permissions"]
fn host_ram_slot_policy_survives_failed_receipt_delivery() {
    let output = Command::new("unshare")
        .args(["--mount", "--propagation", "private", "sh", "-ec"])
        .arg(r#"
mount -t tmpfs -o size=4m,mode=0755 tmpfs /run
policy=/run/tidefs/cache-ram

init=0
"$1" pool cache-ram-slots 1 --initialize >/dev/full 2> /run/init.err || init=$?
test "$(cat "$policy/limit")" = 1
test "$(find "$policy" -maxdepth 1 -type f -name 'slot-*' | wc -l)" -eq 32
slots=$(stat -c '%i %n' "$policy"/slot-*)

update=0
"$1" pool cache-ram-slots 0 >/dev/full 2> /run/update.err || update=$?
test "$(cat "$policy/limit")" = 0
test "$(stat -c '%i %n' "$policy"/slot-*)" = "$slots"

refusal=0
"$1" pool cache-ram-slots 2 --initialize >/dev/full 2> /run/refusal.err || refusal=$?
test "$(cat "$policy/limit")" = 0
test "$(stat -c '%i %n' "$policy"/slot-*)" = "$slots"

test "$("$1" pool cache-ram-slots 1)" = 'Configured host RAM cache slots: 0 -> 1'
test "$(cat "$policy/limit")" = 1
test "$(stat -c '%i %n' "$policy"/slot-*)" = "$slots"
printf 'initialize=%s update=%s refusal=%s\n' "$init" "$update" "$refusal"
cat /run/init.err /run/update.err /run/refusal.err >&2
"#)
        .arg("sh")
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stdout, "initialize=1 update=1 refusal=1\n", "{stderr}");
    let lines: Vec<_> = stderr.lines().collect();
    assert_eq!(lines.len(), 5, "{stderr}");
    assert_eq!(lines[0], "Initialized host RAM cache slots: 1");
    assert_eq!(lines[2], "Configured host RAM cache slots: 1 -> 0");
    for diagnostic in [lines[1], lines[3]] {
        assert!(diagnostic.starts_with("tidefsctl pool cache-ram-slots: failed to write stdout:"), "{stderr}");
        assert!(diagnostic.contains("No space left on device"), "{stderr}");
    }
    assert_eq!(lines[4], "pool cache-ram-slots: a host RAM policy already exists");
}
