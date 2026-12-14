// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{invalid, Lane, Work};
use rustix::fs::{fcntl_add_seals, fcntl_get_seals, fcntl_getfl, memfd_create, MemfdFlags, OFlags, SealFlags};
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

pub fn pair_buffer(parts: [&[u8]; 2]) -> io::Result<File> {
    let buffer = File::from(memfd_create("tidefs-arena-pair", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
    for (i, part) in parts.into_iter().enumerate() {
        if part.len() as u64 != GRAIN_BYTES { return Err(invalid("arena write body length")); }
        buffer.write_all_at(part, i as u64 * GRAIN_BYTES)?;
    }
    fcntl_add_seals(&buffer, sealed())?;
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

pub(super) fn execute(lane: Lane, work: Work, supplied: &File, body: &File, bytes: &mut [u8]) -> io::Result<()> {
    let ticket = work.first;
    let flags = fcntl_getfl(supplied)?;
    if flags.intersects(OFlags::PATH | OFlags::APPEND | OFlags::DIRECT)
        || (lane == Lane::Write && !flags.contains(OFlags::RDWR))
        || (lane == Lane::Read && flags.intersects(OFlags::WRONLY | OFlags::RDWR))
    { return Err(invalid("arena worker member flags")); }
    // A block member's geometry seek must not change the owner's offset.
    let mut member = reopen(supplied, lane == Lane::Write)?;
    let reopened = member.metadata()?;
    let mut label_bytes = vec![0; POOL_LABEL_SIZE];
    member.read_exact_at(&mut label_bytes, 0)?;
    let label = decode_label(&label_bytes).map_err(|_| invalid("arena worker member label"))?;
    let length = if reopened.is_file() { reopened.len() } else { member.seek(SeekFrom::End(0))? };
    if label.pool_guid != ticket.identity.pool || label.device_guid != ticket.identity.member
        || label.device_count != 1 || label.features_incompat & OVERWRITE_ARENA_INCOMPAT == 0
        || label.device_capacity_bytes != length
    { return Err(invalid("arena worker member differs from ticket")); }
    let geo = Geometry::from_member_bytes(length, POOL_LABEL_SIZE as u64).ok_or_else(|| invalid("arena worker geometry"))?;
    let offset = |grain| geo.data_offset(grain).ok_or_else(|| invalid("arena worker grain out of bounds"));
    let first = offset(ticket.grain)?;
    let seals = fcntl_get_seals(body)?;
    match lane {
        Lane::Read => {
            if body.metadata()?.len() != 0 || !seals.is_empty() { return Err(invalid("arena worker output buffer")); }
            member.read_exact_at(bytes, first)?;
            if blake3::hash(bytes).as_bytes() != &ticket.digest { return Err(invalid("arena worker grain digest differs")); }
            body.write_all_at(bytes, 0)?;
            fcntl_add_seals(body, sealed())?;
            Ok(())
        }
        Lane::Write => {
            if body.metadata()?.len() != GRAIN_BYTES * work.grains() as u64 || !seals.contains(sealed()) {
                return Err(invalid("arena worker input buffer"));
            }
            body.read_exact_at(bytes, 0)?;
            if blake3::hash(bytes).as_bytes() != &ticket.digest { return Err(invalid("arena worker input digest differs")); }
            if let Some(second) = work.second {
                let offset = offset(second.grain)?;
                let mut right = vec![0; GRAIN_BYTES as usize];
                body.read_exact_at(&mut right, GRAIN_BYTES)?;
                if blake3::hash(&right).as_bytes() != &second.digest { return Err(invalid("arena second input digest differs")); }
                // No member writes until both destinations and bodies validate.
                place(&member, bytes, first, ticket)?;
                place(&member, &right, offset, second)
            } else {
                place(&member, bytes, first, ticket)
            }
        }
    }
}

fn place(member: &File, body: &[u8], offset: u64, ticket: super::Ticket) -> io::Result<()> {
    use crate::overwrite_arena::phase_trace::{mark, stamp};
    mark(stamp(), b'B', ticket.identity.pool, ticket.birth);
    let result = member.write_all_at(body, offset);
    mark(stamp(), b'E', ticket.identity.pool, ticket.birth);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overwrite_arena::{host::Ticket, seed};
    use tidefs_canonical_frame::{DatasetId, overwrite_arena::Identity};

    #[test]
    fn invalid_second_body_writes_neither_destination() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let identity = Identity { pool: [1; 16], member: [2; 16] };
        seed::create_disposable_layout(&path, "arena-qa-pair-input", identity, DatasetId([3; 16]), &[4; 32], 8, true).unwrap();
        let member = OpenOptions::new().read(true).write(true).open(path).unwrap();
        let n = GRAIN_BYTES as usize;
        let left = vec![0x11; n];
        let right = vec![0x22; n];
        let digest = |body: &[u8]| *blake3::hash(body).as_bytes();
        let ticket = |grain, serial, digest| Ticket { identity, serial, birth: (1, serial), grain, digest };
        let first = ticket(3, 10, digest(&left));
        let second = ticket(4, 11, digest(&right));
        let body = pair_buffer([&left, &right]).unwrap();
        let geo = Geometry::from_member_bytes(member.metadata().unwrap().len(), POOL_LABEL_SIZE as u64).unwrap();
        let mut scratch = vec![0; n];
        for bad in [Ticket { digest: digest(&left), ..second }, Ticket { grain: 8, ..second }] {
            assert!(execute(Lane::Write, Work::pair(first, bad).unwrap(), &member, &body, &mut scratch).is_err());
            for grain in [3, 4] {
                member.read_exact_at(&mut scratch, geo.data_offset(grain).unwrap()).unwrap();
                assert!(scratch.iter().all(|&b| b == 0));
            }
        }
        assert!(Work::pair(first, Ticket { grain: 3, ..second }).is_err());
        assert!(Work::pair(first, Ticket { birth: (2, 11), ..second }).is_err());
        execute(Lane::Write, Work::pair(first, second).unwrap(), &member, &body, &mut scratch).unwrap();
        for (grain, expected) in [(3, left), (4, right)] {
            member.read_exact_at(&mut scratch, geo.data_offset(grain).unwrap()).unwrap();
            assert_eq!(scratch, expected);
        }
    }
}
