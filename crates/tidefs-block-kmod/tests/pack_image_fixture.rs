// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Produce the kernel VM's input through the real canonical volume packer.
use std::{fs, path::PathBuf, sync::Arc};
use tidefs_local_member::{
    AttachedVolume, DatasetId, LocalPool, MemberIdentity, PackDirectory, PackTarget,
    LABEL_AREA_BYTES,
};
#[test]
#[ignore = "set TIDEFS_KMOD_PACK_FIXTURE to a NEW directory on an admitted local filesystem; consume with pack_image_guest.sh"]
fn produce_dense_volume_pack() {
    let dest = PathBuf::from(std::env::var_os("TIDEFS_KMOD_PACK_FIXTURE").unwrap());
    fs::create_dir(&dest).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("member");
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let vol = DatasetId([4; 16]);
    let mut p =
        LocalPool::create_reclaimable(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    p.create_volume(vol, 16384).unwrap();
    let bytes: Vec<_> = (0..16384).map(|i| (i % 251) as u8).collect();
    p.write_volume(vol, 0, &bytes).unwrap();
    drop(p);
    let mut v = AttachedVolume::open(&path, id, vol, 0).unwrap();
    let dir = Arc::new(PackDirectory::open(tmp.path()).unwrap());
    let mut plan = v.plan_pack_copy(dir).unwrap();
    let r = plan
        .stage(&mut v, PackTarget::from_bytes(6 * 4096).unwrap(), 5, None)
        .unwrap()
        .unwrap()
        .seal()
        .unwrap();
    plan.accept(&v, r).unwrap();
    let copy = plan.finish(&v).unwrap();
    let name = copy.placements().next().unwrap().1.pack().name();
    assert_eq!(copy.read(0, bytes.len()).unwrap(), bytes);
    fs::copy(tmp.path().join(&name), dest.join("source.pack")).unwrap();
    fs::write(dest.join("expected"), bytes).unwrap();
    let hex = name.strip_suffix(".tpack").unwrap();
    fs::write(dest.join("words"), format!("{}\n", words(hex))).unwrap();
    // Correct envelope and body *hashes*, invalid dense ordering. The
    // kernel must check rows even when the supplied pack ID is genuine.
    let mut wrong = fs::read(dest.join("source.pack")).unwrap();
    wrong[8192 + 40..8192 + 48].fill(0);
    let body = *blake3::hash(&wrong[4096..]).as_bytes();
    wrong[48..80].copy_from_slice(&body);
    let id = blake3::hash(&wrong[..4096]);
    fs::write(dest.join("wrong-row.pack"), wrong).unwrap();
    fs::write(
        dest.join("wrong-words"),
        format!("{}\n", words(id.to_hex().as_str())),
    )
    .unwrap();
}
fn words(hex: &str) -> String {
    hex.as_bytes()
        .chunks_exact(16)
        .map(|c| format!("0x{}", std::str::from_utf8(c).unwrap()))
        .collect::<Vec<_>>()
        .join(" ")
}
