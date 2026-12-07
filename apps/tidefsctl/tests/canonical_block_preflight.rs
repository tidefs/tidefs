// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "block-volume"))]
use std::{fs, path::Path};
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
#[path = "support/ublk.rs"]
#[allow(dead_code)]
mod ublk;
use ublk::{expect_refused, export_command};
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const VOL: DatasetId = DatasetId([4; 16]);

#[test]
#[ignore = "requires isolated Linux guest with no /dev/ublk-control and a local TMPDIR"]
fn missing_ublk_control_refuses_before_canonical_takeover() {
    assert!(!Path::new("/dev/ublk-control").try_exists().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let mut pool =
        LocalPool::create_reclaimable(&member, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    let stamp = pool.create_volume(VOL, 8192).unwrap();
    drop(pool);
    let before = fs::read(&member).unwrap();
    for writable in [false, true] {
        let mut cmd = export_command(&member, VOL, stamp.generation.get(), None);
        // Exercise the missing-control reason even on older developer kernels.
        cmd.env("TIDEFS_ALLOW_KERNEL_BELOW_BASELINE", "1");
        if !writable {
            cmd.arg("--read-only");
        }
        expect_refused(cmd, "ublk host preflight: MissingUblkControl");
        assert_eq!(fs::read(&member).unwrap(), before);
        let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
        assert_eq!(
            reader.recover_pool(stamp.generation.get()).unwrap().stamp(),
            stamp
        );
    }
}
