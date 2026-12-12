// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::parser::{parse_dataset_path, MAX_DATASET_PATH_LEN};
use rustix::fs::{flock, FlockOperation};
use tidefs_block_volume_adapter_ublk_control_runtime::{
    block_sysfs::{boot_id, UblkDiskIncarnation},
    control_slot_guard::PendingUblkSlot,
};

// Boot-local record: Pool UUID, Linux boot UUID, ublk ID, disk sequence
// (allocation token while ID is the pending sentinel), exact volume to EOF.
const HEADER: usize = 16 + 36 + 4 + 8;
const PENDING: u32 = u32::MAX;

pub(super) enum DiskRecord {
    Pending(PendingUblkSlot),
    Published(UblkDiskIncarnation),
}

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

    pub(super) fn read(&self) -> io::Result<DiskRecord> {
        let (record, volume) = self.read_record()?;
        if volume != self.volume {
            return Err(invalid_record());
        }
        Ok(record)
    }

    fn read_record(&self) -> io::Result<(DiskRecord, String)> {
        let mut header = [0; HEADER];
        let mut record = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&self.path)?;
        record.read_exact(&mut header)?;
        if header[..16] != self.uuid {
            return Err(invalid_record());
        }
        let boot = std::str::from_utf8(&header[16..52]).map_err(|_| invalid_record())?;
        if boot != boot_id()? {
            return Err(io::Error::other(
                "ublk recovery record is from another kernel boot",
            ));
        }
        let mut name = Vec::new();
        // Bound the read even if the record is damaged. The parser rejects
        // a suffix longer than the longest valid name, or an invalid name.
        record
            .take((MAX_DATASET_PATH_LEN + 1) as u64)
            .read_to_end(&mut name)?;
        let volume = std::str::from_utf8(&name).map_err(|_| invalid_record())?;
        let volume = parse_dataset_path(volume).map_err(|_| invalid_record())?;
        let id = u32::from_le_bytes(header[52..56].try_into().unwrap());
        let identity = u64::from_le_bytes(header[56..64].try_into().unwrap());
        let disk = if id == PENDING {
            DiskRecord::Pending(PendingUblkSlot::from_token(identity)?)
        } else {
            if identity == 0 {
                return Err(invalid_record());
            }
            DiskRecord::Published(UblkDiskIncarnation {
                boot_id: boot.to_owned(),
                dev_id: id,
                diskseq: identity,
            })
        };
        Ok((disk, volume))
    }

    pub(super) fn arm_allocation(&self) -> io::Result<PendingUblkSlot> {
        let mut bytes = [0; 8];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let token = u64::from_le_bytes(bytes);
        let slot = PendingUblkSlot::from_token(token)?;
        self.write(&boot_id()?, PENDING, token)?;
        Ok(slot)
    }

    pub(super) fn publish(&self, disk: UblkDiskIncarnation) -> io::Result<()> {
        if disk.dev_id == PENDING || disk.diskseq == 0 {
            return Err(io::Error::other("invalid Linux disk identity"));
        }
        self.write(&disk.boot_id, disk.dev_id, disk.diskseq)
    }

    fn write(&self, boot: &str, id: u32, identity: u64) -> io::Result<()> {
        if boot.len() != 36 {
            return Err(io::Error::other("invalid Linux boot UUID"));
        }
        let temporary = self.path.with_extension("tmp");
        remove_if_present(&temporary)?;
        let mut record = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        record.write_all(&self.uuid)?;
        record.write_all(boot.as_bytes())?;
        record.write_all(&id.to_le_bytes())?;
        record.write_all(&identity.to_le_bytes())?;
        record.write_all(self.volume.as_bytes())?;
        fs::rename(temporary, &self.path)
    }

    pub(super) fn require_no_published_record(&self) -> io::Result<()> {
        // A pending record without a carrier claim cannot have allocated:
        // the claim comes first and is released only after safe cleanup.
        // Here the prior name is not recovery authority. Validate the whole
        // record, but allow a new allocation token for a different name.
        match self.read_record() {
            Ok((DiskRecord::Pending(_), _)) => Ok(()),
            Ok((DiskRecord::Published(_), _)) => Err(io::Error::other(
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

fn invalid_record() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "record does not bind this Pool and volume",
    )
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
