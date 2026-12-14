// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Device-mapper snapshots can lose their sector map despite durable leaves.

use rustix::fs::{makedev, open, Mode, OFlags};
use rustix::ioctl::{ioctl, opcode, Opcode, Updater};
use std::{fs, io, mem, path::PathBuf};

// Linux UAPI dm-ioctl.h. The opcode encodes only the header size; Linux
// uses data_size for the size of the initialized header and trailing buffer.
#[repr(C)]
struct DmHeader {
    version: [u32; 3],
    data_size: u32,
    data_start: u32,
    target_count: u32,
    open_count: i32,
    flags: u32,
    event_nr: u32,
    padding: u32,
    dev: u64,
    name: [u8; 128],
    uuid: [u8; 129],
    data: [u8; 7],
}

const HEADER: usize = mem::size_of::<DmHeader>();
const _: () = assert!(HEADER == 312);
const DM_TABLE_STATUS: Opcode = opcode::read_write::<DmHeader>(0xfd, 12);
const ACTIVE_PRESENT: u32 = 1 << 5;
const SUSPENDED: u32 = 1 << 1;
const BUFFER_FULL: u32 = 1 << 8;
const NOFLUSH: u32 = 1 << 11;

#[repr(C)]
struct DmStatus {
    header: DmHeader,
    targets: [u8; 8192],
}

fn unknown() -> io::Error {
    io::Error::other("cannot observe complete active device-mapper pack backing status")
}

#[allow(unsafe_code)]
pub(super) fn verify_snapshot_policy(nodes: &[PathBuf]) -> io::Result<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    let control = open(
        "/dev/mapper/control",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| {
        io::Error::other(format!(
            "cannot inspect device-mapper pack backing: {error}"
        ))
    })?;
    for node in nodes {
        let identity = fs::read_to_string(node.join("dev"))?;
        let (major, minor) = identity.trim_end().split_once(':').ok_or_else(unknown)?;
        let dev = makedev(
            major.parse().map_err(|_| unknown())?,
            minor.parse().map_err(|_| unknown())?,
        );
        let mut status = DmStatus {
            header: DmHeader {
                version: [4, 0, 0],
                data_size: mem::size_of::<DmStatus>() as u32,
                data_start: HEADER as u32,
                target_count: 0,
                open_count: 0,
                flags: NOFLUSH,
                event_nr: 0,
                padding: 0,
                dev: dev.into(),
                name: [0; 128],
                uuid: [0; 129],
                data: [0; 7],
            },
            targets: [0; 8192],
        };
        // Request live status, not the table parameters (which can hold keys).
        // SAFETY: the initialized C-layout value includes the entire buffer
        // named by data_size. This ioctl passes its pointer to the kernel.
        unsafe {
            ioctl(
                &control,
                Updater::<DM_TABLE_STATUS, DmStatus>::new(&mut status),
            )
        }
        .map_err(|error| {
            io::Error::other(format!(
                "cannot inspect device-mapper pack backing: {error}"
            ))
        })?;
        let h = &status.header;
        if h.version[0] != 4
            || h.dev != u64::from(dev)
            || h.data_start as usize != HEADER
            || h.flags & (ACTIVE_PRESENT | SUSPENDED | BUFFER_FULL) != ACTIVE_PRESENT
        {
            return Err(unknown());
        }
        let len = (h.data_size as usize)
            .checked_sub(HEADER)
            .ok_or_else(unknown)?;
        let data = status.targets.get(..len).ok_or_else(unknown)?;
        verify_targets(data, h.target_count)?;
    }
    Ok(())
}

fn verify_targets(data: &[u8], count: u32) -> io::Result<()> {
    if count == 0 {
        return Err(unknown());
    }
    let mut at = 0;
    for index in 0..count {
        // dm_target_spec is 40 bytes. In STATUS, next is relative to the
        // first spec, not to this one. data_size ends at the final NUL.
        let spec = data.get(at..at + 40).ok_or_else(unknown)?;
        let next = u32::from_ne_bytes(spec[20..24].try_into().unwrap()) as usize;
        let name = nul_field(&spec[24..]).ok_or_else(unknown)?.0;
        let last = index == count - 1;
        let end = if last { data.len() } else { next };
        let body = data.get(at + 40..end).ok_or_else(unknown)?;
        let (status, padding) = nul_field(body).ok_or_else(unknown)?;
        let terminated = end - padding.len();
        if next != (terminated + 7) & !7 || (last && !padding.is_empty()) {
            return Err(unknown());
        }
        if name == b"snapshot" {
            let metadata_sectors = snapshot_metadata(status);
            if !include!("named_pack_dm_snapshot.inc") {
                return Err(if metadata_sectors == Some(0) {
                    io::Error::other("pack backing uses a transient device-mapper snapshot")
                } else {
                    io::Error::other("cannot verify device-mapper pack snapshot metadata")
                });
            }
        }
        at = next;
    }
    Ok(())
}

fn nul_field(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = bytes.iter().position(|&byte| byte == 0)?;
    Some((&bytes[..end], &bytes[end + 1..]))
}

fn snapshot_metadata(status: &[u8]) -> Option<u64> {
    let mut fields = std::str::from_utf8(status).ok()?.split_ascii_whitespace();
    let (allocated, total) = fields.next()?.split_once('/')?;
    allocated.parse::<u64>().ok()?;
    total.parse::<u64>().ok()?;
    let metadata = fields.next()?.parse().ok()?;
    fields.next().is_none().then_some(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(data: &mut Vec<u8>, name: &str, status: &str) {
        let at = data.len().next_multiple_of(8);
        let len = at + 40 + status.len() + 1;
        data.resize(len, 0);
        data[at + 20..at + 24].copy_from_slice(&(len.next_multiple_of(8) as u32).to_ne_bytes());
        data[at + 24..at + 24 + name.len()].copy_from_slice(name.as_bytes());
        data[at + 40..len - 1].copy_from_slice(status.as_bytes());
    }

    #[test]
    fn checks_all_active_snapshot_targets() {
        let mut data = Vec::new();
        target(&mut data, "linear", "");
        target(&mut data, "snapshot", "128/2048 16");
        assert!(verify_targets(&data, 2).is_ok());
        assert!(verify_targets(&data, 1).is_err());
        assert!(verify_targets(&data[..data.len() - 1], 2).is_err());
        target(&mut data, "snapshot", "128/2048 0");
        assert_eq!(
            verify_targets(&data, 3).unwrap_err().to_string(),
            "pack backing uses a transient device-mapper snapshot"
        );
        data.clear();
        target(&mut data, "snapshot", "Invalid");
        assert!(verify_targets(&data, 1).is_err());
    }
}
