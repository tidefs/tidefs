// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::{flock, FlockOperation};
use tidefs_block_volume_adapter_ublk_control_runtime::block_sysfs::UblkDiskIncarnation;

// Pool UUID, Linux boot UUID, ublk ID, diskseq, exact volume name to EOF.
const HEADER: usize = 16 + 36 + 4 + 8;

pub(super) struct StandaloneBlockOwner<'a> {
    _exclusion: File,
    path: PathBuf,
    uuid: [u8; 16],
    volume: &'a str,
}

impl<'a> StandaloneBlockOwner<'a> {
    pub(super) fn acquire(runtime: &Path, uuid: [u8; 16], volume: &'a str) -> io::Result<Self> {
        fs::create_dir_all(runtime)?;
        let directory = File::open(runtime)?;
        // Serialize stale-lock inspection and replacement by standalone attach attempts.
        flock(&directory, FlockOperation::NonBlockingLockExclusive)?;
        Ok(Self {
            _exclusion: directory,
            path: runtime.join("ublk-disk"),
            uuid,
            volume,
        })
    }

    pub(super) fn read(&self) -> io::Result<UblkDiskIncarnation> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "record does not bind this Pool and volume",
            )
        };
        let mut bytes = vec![0u8; HEADER + self.volume.len()];
        let mut record = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&self.path)?;
        record.read_exact(&mut bytes)?;
        if record.read(&mut [0])? != 0
            || bytes[..16] != self.uuid
            || bytes[HEADER..] != *self.volume.as_bytes()
        {
            return Err(invalid());
        }
        Ok(UblkDiskIncarnation {
            boot_id: std::str::from_utf8(&bytes[16..52])
                .map_err(|_| invalid())?
                .to_owned(),
            dev_id: u32::from_le_bytes(bytes[52..56].try_into().unwrap()),
            diskseq: u64::from_le_bytes(bytes[56..64].try_into().unwrap()),
        })
    }

    pub(super) fn publish(&self, disk: UblkDiskIncarnation) -> io::Result<()> {
        if disk.boot_id.len() != 36 || disk.diskseq == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Linux disk identity",
            ));
        }
        let temporary = self.path.with_extension("tmp");
        remove_if_present(&temporary)?;
        let mut record = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        record.write_all(&self.uuid)?;
        record.write_all(disk.boot_id.as_bytes())?;
        record.write_all(&disk.dev_id.to_le_bytes())?;
        record.write_all(&disk.diskseq.to_le_bytes())?;
        record.write_all(self.volume.as_bytes())?;
        fs::rename(temporary, &self.path)
    }

    pub(super) fn require_absent(&self) -> io::Result<()> {
        match fs::symlink_metadata(&self.path) {
            Ok(_) => Err(io::Error::other(
                "recorded ublk disk still requires same-boot recovery",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn clear(&self) -> io::Result<()> {
        remove_if_present(&self.path)
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
