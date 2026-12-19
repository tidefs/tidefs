// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{invalid, Lane, Ticket};
use rustix::fs::{fallocate, FallocateFlags, fcntl_add_seals, fcntl_get_seals, fcntl_getfl, memfd_create, MemfdFlags, OFlags, SealFlags};
use std::{fs::{File, OpenOptions}, io::{self, Seek, SeekFrom}, os::{fd::AsRawFd, unix::fs::{FileExt, FileTypeExt, MetadataExt}}};
use tidefs_canonical_frame::overwrite_arena::{Geometry, GRAIN_BYTES};
use tidefs_types_pool_label_core::{decode_label, features::OVERWRITE_ARENA_INCOMPAT, POOL_LABEL_SIZE};

fn sealed() -> SealFlags { SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL }

pub fn buffer(content: Option<&[u8]>) -> io::Result<File> {
    let buffer = File::from(memfd_create("tidefs-arena-grain", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
    if let Some(content) = content {
        if content.len() as u64 != GRAIN_BYTES { return Err(invalid("arena write body length")); }
        buffer.write_all_at(content, 0)?;
        fcntl_add_seals(&buffer, sealed())?;
    }
    Ok(buffer)
}

pub fn read_result(body: &File, digest: &[u8; 32]) -> io::Result<Box<[u8]>> {
    if body.metadata()?.len() != GRAIN_BYTES || !fcntl_get_seals(body)?.contains(sealed()) {
        return Err(invalid("arena read result is not sealed"));
    }
    let mut bytes = vec![0; GRAIN_BYTES as usize].into_boxed_slice();
    body.read_exact_at(&mut bytes, 0)?;
    if blake3::hash(&bytes).as_bytes() != digest { return Err(invalid("arena read result digest differs")); }
    Ok(bytes)
}

pub fn read_only(supplied: &File) -> io::Result<File> {
    reopen(supplied, false)
}

fn reopen(supplied: &File, write: bool) -> io::Result<File> {
    let original = supplied.metadata()?;
    if !(original.is_file() || original.file_type().is_block_device()) {
        return Err(invalid("arena worker member is not byte-addressable"));
    }
    let member = OpenOptions::new().read(true).write(write)
        .open(format!("/proc/self/fd/{}", supplied.as_raw_fd()))?;
    let reopened = member.metadata()?;
    if (original.dev(), original.ino(), original.rdev()) != (reopened.dev(), reopened.ino(), reopened.rdev()) {
        return Err(invalid("arena worker member identity differs"));
    }
    Ok(member)
}

pub(super) fn execute(lane: Lane, ticket: Ticket, supplied: &File, body: Option<&File>, bytes: &mut [u8]) -> io::Result<()> {
    let writes = lane != Lane::Read;
    let flags = fcntl_getfl(supplied)?;
    if flags.intersects(OFlags::PATH | OFlags::APPEND | OFlags::DIRECT)
        || (writes && !flags.contains(OFlags::RDWR))
        || (lane == Lane::Read && flags.intersects(OFlags::WRONLY | OFlags::RDWR))
    { return Err(invalid("arena worker member flags")); }
    // A block member's geometry seek must not change the owner's offset.
    let mut member = reopen(supplied, writes)?;
    let reopened = member.metadata()?;
    if lane == Lane::Trim && (!reopened.is_file() || body.is_some() || ticket.digest != [0; 32]) {
        return Err(invalid("arena trim requires a regular member and no payload"));
    }
    let mut label_bytes = vec![0; POOL_LABEL_SIZE];
    member.read_exact_at(&mut label_bytes, 0)?;
    let label = decode_label(&label_bytes).map_err(|_| invalid("arena worker member label"))?;
    let length = if reopened.is_file() { reopened.len() } else { member.seek(SeekFrom::End(0))? };
    if label.pool_guid != ticket.identity.pool || label.device_guid != ticket.identity.member
        || label.device_count != 1 || label.features_incompat & OVERWRITE_ARENA_INCOMPAT == 0
        || label.device_capacity_bytes != length
    { return Err(invalid("arena worker member differs from ticket")); }
    let offset = Geometry::from_member_bytes(length, POOL_LABEL_SIZE as u64)
        .and_then(|geo| geo.data_offset(ticket.grain)).ok_or_else(|| invalid("arena worker grain out of bounds"))?;
    if lane == Lane::Trim {
        return fallocate(&member, FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE, offset, GRAIN_BYTES)
            .map_err(Into::into);
    }
    let body = body.ok_or_else(|| invalid("arena body missing"))?;
    let seals = fcntl_get_seals(body)?;
    match lane {
        Lane::Read => {
            if body.metadata()?.len() != 0 || !seals.is_empty() { return Err(invalid("arena worker output buffer")); }
            member.read_exact_at(bytes, offset)?;
            if blake3::hash(bytes).as_bytes() != &ticket.digest { return Err(invalid("arena worker grain digest differs")); }
            body.write_all_at(bytes, 0)?;
            fcntl_add_seals(body, sealed())?;
            Ok(())
        }
        Lane::Write => {
            if body.metadata()?.len() != GRAIN_BYTES || !seals.contains(sealed()) { return Err(invalid("arena worker input buffer")); }
            body.read_exact_at(bytes, 0)?;
            if blake3::hash(bytes).as_bytes() != &ticket.digest { return Err(invalid("arena worker input digest differs")); }
            member.write_all_at(bytes, offset)
        }
        Lane::Trim => unreachable!("handled without body"),
    }
}
