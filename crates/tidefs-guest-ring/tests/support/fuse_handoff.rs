// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Each candidate gets a fresh mountpoint. Cleanup may remove only the empty
//! directory itself, never recursively traverse an uncertain FUSE mount.
use std::{
    fs, io,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};
use tidefs_local_member::{
    AttachedNamespace, DatasetId, Error, MemberIdentity, MemberReader, RootStamp,
};

#[derive(Clone, Copy)]
pub(super) enum Mode {
    ReadOnly,
    Edit,
}
struct Candidate {
    point: PathBuf,
    old_dev: u64,
    child: Child,
    err: fs::File,
}
impl Candidate {
    fn start(
        ctl: &Path,
        member: &Path,
        id: MemberIdentity,
        dataset: DatasetId,
        floor: u64,
        digest: [u8; 32],
        mode: Mode,
    ) -> io::Result<Self> {
        let point = tempfile::tempdir()?;
        let old_dev = fs::metadata(point.path())?.dev();
        let err = tempfile::tempfile()?;
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let child = Command::new(ctl)
            .args(["filesystem", "probe-canonical-fuse", &hex(&id.pool)])
            .arg(point.path())
            .args([
                "--canonical-member",
                &hex(&id.member),
                "--filesystem",
                &hex(&dataset.0),
                match mode {
                    Mode::ReadOnly => "--read-only",
                    Mode::Edit => "--canonical-edit",
                },
                "--minimum-generation",
                &floor.to_string(),
                "--expected-root-digest",
                &hex(&digest),
                "--devices",
            ])
            .arg(member)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err.try_clone()?)
            .spawn()?;
        Ok(Self {
            point: point.keep(),
            old_dev,
            child,
            err,
        })
    }
    fn diagnostic(&self) -> String {
        let mut b = [0; 4096];
        let n = self.err.read_at(&mut b, 0).unwrap_or(0);
        String::from_utf8_lossy(&b[..n]).into_owned()
    }
    fn mounted(&self) -> io::Result<bool> {
        Ok(fs::metadata(&self.point)?.dev() != self.old_dev)
    }
    fn wait(&mut self, ready: bool) -> io::Result<Option<ExitStatus>> {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if let Some(s) = self.child.try_wait()? {
                return Ok(Some(s));
            }
            if ready && self.mounted()? {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(io::Error::other(format!(
            "host FUSE deadline: {}",
            self.diagnostic()
        )))
    }
    fn unmount(&self) -> bool {
        ["fusermount3", "fusermount"].iter().any(|bin| {
            Command::new(bin)
                .args(["-u", "--"])
                .arg(&self.point)
                .status()
                .is_ok_and(|s| s.success())
        })
    }
}
impl Drop for Candidate {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !matches!(self.mounted(), Ok(false)) {
            self.unmount();
        }
        let _ = fs::remove_dir(&self.point);
    }
}

pub(super) fn refuse(
    ctl: &Path,
    member: &Path,
    id: MemberIdentity,
    ds: DatasetId,
    floor: u64,
    digest: [u8; 32],
    mode: Mode,
    reason: &str,
) -> io::Result<()> {
    let mut m = Candidate::start(ctl, member, id, ds, floor, digest, mode)?;
    let status = m.wait(false)?;
    if status.is_none_or(|s| s.success()) || m.mounted()? || !m.diagnostic().contains(reason) {
        return Err(io::Error::other(format!(
            "expected {reason}, got {status:?}: {}",
            m.diagnostic()
        )));
    }
    Ok(())
}

pub(super) fn take_over(
    ctl: &Path,
    member: &Path,
    id: MemberIdentity,
    ds: DatasetId,
    prior: RootStamp,
    guest_ino: u64,
) -> io::Result<()> {
    let released = MemberReader::open(member, id)
        .unwrap()
        .recover_root(prior.generation.get() + 3)
        .unwrap()
        .stamp;
    assert_ne!(released.digest, prior.digest);
    let before = fs::read(member)?;
    let floor = released.generation.get();
    let mut expected = (0..811).map(|i| (i * 13 + 1) as u8).collect::<Vec<_>>();
    for mode in [Mode::ReadOnly, Mode::Edit] {
        refuse(
            ctl,
            member,
            id,
            ds,
            floor,
            prior.digest,
            mode,
            "RootDigestMismatch",
        )?;
        assert!(
            fs::read(member)? == before,
            "stale host mount changed the member"
        );
    }
    let mut reader = Candidate::start(ctl, member, id, ds, floor, released.digest, Mode::ReadOnly)?;
    if let Some(status) = reader.wait(true)? {
        return Err(io::Error::other(format!(
            "host reader {status}: {}",
            reader.diagnostic()
        )));
    }
    let fresh = reader.point.join("fresh");
    assert_eq!(fs::metadata(&fresh)?.ino(), guest_ino);
    assert_eq!(fs::read(&fresh)?, expected);
    assert_eq!(
        fs::OpenOptions::new()
            .write(true)
            .open(&fresh)
            .unwrap_err()
            .raw_os_error(),
        Some(rustix::io::Errno::ROFS.raw_os_error())
    );
    refuse(
        ctl,
        member,
        id,
        ds,
        floor,
        released.digest,
        Mode::Edit,
        "MemberBusy",
    )?;
    assert!(reader.unmount());
    assert!(reader.wait(false)?.is_some_and(|s| s.success()));
    drop(reader);
    assert!(
        fs::read(member)? == before,
        "host reader or refused writer changed member bytes"
    );
    let mut m = Candidate::start(ctl, member, id, ds, floor, released.digest, Mode::Edit)?;
    if let Some(status) = m.wait(true)? {
        return Err(io::Error::other(format!(
            "host mount {status}: {}",
            m.diagnostic()
        )));
    }
    let p = m.point.join("fresh");
    let f = fs::OpenOptions::new().read(true).write(true).open(&p)?;
    assert_eq!(fs::read(&p)?, expected);
    assert_eq!(f.metadata()?.ino(), guest_ino);
    let patch = b"host\0FUSE\xff";
    f.write_all_at(patch, 417)?;
    expected[417..417 + patch.len()].copy_from_slice(patch);
    f.sync_all()?;
    let renamed = m.point.join("from-host");
    fs::rename(&p, &renamed)?;
    fs::File::open(&m.point)?.sync_all()?;
    assert_eq!(fs::metadata(&renamed)?.ino(), guest_ino);
    drop(f);
    assert!(m.unmount());
    assert!(m.wait(false)?.is_some_and(|s| s.success()));
    drop(m);
    let mut v =
        AttachedNamespace::read_only(member, id, ds, released.generation.get() + 3).unwrap();
    assert!(matches!(v.lookup(b"fresh"), Err(Error::NameNotFound)));
    let n = v.lookup(b"from-host").unwrap();
    assert_eq!(n.get(), guest_ino);
    assert_eq!(v.read(n, 0, 4096).unwrap(), expected);
    let records = v.lookup(b"records").unwrap();
    let bytes = (0..63)
        .map(|i| format!("{i:04}\0{:059}", i + 1))
        .collect::<String>();
    assert_eq!(v.read(records, 0, 4096).unwrap(), bytes.as_bytes());
    let other = v.lookup(b"other").unwrap();
    assert_eq!(v.read(other, 0, 4096).unwrap(), b"second");
    assert_eq!(v.entries().unwrap().len(), 3);
    Ok(())
}
