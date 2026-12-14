// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One durable voter boundary and one log. Bytes beyond the published end are
//! not entries, including a complete append whose publication never happened.
use super::invalid;
use crate::{transport::wire, Domain, Id, E};
use openraft::Vote;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

const LEGACY_MAGIC: &[u8; 8] = b"TIDERA01";
const DISK_SURRENDER_MAGIC: &[u8; 8] = b"TIDERA02";
const BOUNDARY_LIMIT: usize = 4096;
// End each append at a fresh file block on the supported storage profile; an
// uncommitted append must not modify the block containing a published tail.
const ALIGN: usize = 4096;
const HEADER: usize = 4 + 32;
const ZERO: [u8; ALIGN] = [0; ALIGN];

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VolumeJournal {
    pub id: [u8; 32],
    pub roster: [u8; 32],
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Boundary {
    pub domain: Domain,
    pub node: u64,
    /// A filesystem voter must match this exact member enrollment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem_journal: Option<[u8; 32]>,
    /// Local binding identity and the fixed authenticated block admission roster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_journal: Option<VolumeJournal>,
    pub vote: Option<Vote<u64>>,
    pub committed: Option<Id>,
    pub end: u64,
}
impl Boundary {
    fn magic(&self) -> &'static [u8; 8] {
        if self.domain.disk_surrender { DISK_SURRENDER_MAGIC } else { LEGACY_MAGIC }
    }

    pub fn read(dir: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        File::open(dir.join("image"))?
            .take((BOUNDARY_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)?;
        if !(40..=BOUNDARY_LIMIT).contains(&bytes.len())
            || !matches!(&bytes[..8], b"TIDERA01" | b"TIDERA02")
            || blake3::hash(&bytes[40..]).as_bytes() != &bytes[8..40]
        {
            return Err(invalid());
        }
        let boundary: Self = serde_json::from_slice(&bytes[40..])?;
        if &bytes[..8] != boundary.magic() {
            return Err(invalid());
        }
        Ok(boundary)
    }
    pub fn publish(&self, dir: &Path) -> io::Result<()> {
        let body = serde_json::to_vec(self)?;
        if 40 + body.len() > BOUNDARY_LIMIT {
            return Err(invalid());
        }
        let tmp = dir.join("image.next");
        let mut file = File::create(&tmp)?;
        file.write_all(self.magic())?;
        file.write_all(blake3::hash(&body).as_bytes())?;
        file.write_all(&body)?;
        file.sync_all()?;
        fs::rename(tmp, dir.join("image"))?;
        File::open(dir)?.sync_all()
    }
    pub fn log_binding(&self) -> blake3::Hasher {
        let mut h = blake3::Hasher::new();
        h.update(b"TIDEFS:voter-entries\0");
        h.update(&self.domain.pool);
        h.update(&self.domain.dataset);
        h.update(&self.domain.wire_root());
        h.update(&self.node.to_le_bytes());
        if let Some(identity) = self.filesystem_journal {
            h.update(&identity);
        }
        if let Some(journal) = &self.volume_journal {
            h.update(&journal.id);
            h.update(&journal.roster);
        }
        h
    }
}

#[derive(Clone, Copy)]
pub(super) struct Span {
    pub id: Id,
    pub start: u64,
    pub end: u64,
}
fn digest(binding: &blake3::Hasher, raw: &[u8]) -> blake3::Hash {
    let mut h = binding.clone();
    h.update(raw);
    h.finalize()
}
fn padding(n: usize) -> usize {
    (ALIGN - (HEADER + n) % ALIGN) % ALIGN
}
fn next(start: u64, n: usize) -> io::Result<u64> {
    start
        .checked_add((HEADER + n + padding(n)) as u64)
        .ok_or_else(invalid)
}
pub(super) fn write(
    file: &mut File,
    binding: &blake3::Hasher,
    domain: &Domain,
    e: &E,
    start: u64,
) -> io::Result<Span> {
    let mut raw = Vec::new();
    wire::put_entry(domain, e, &mut raw)?;
    let end = next(start, raw.len())?;
    file.write_all(&(raw.len() as u32).to_le_bytes())?;
    file.write_all(digest(binding, &raw).as_bytes())?;
    file.write_all(&raw)?;
    file.write_all(&ZERO[..padding(raw.len())])?;
    Ok(Span {
        id: e.log_id,
        start,
        end,
    })
}

pub(super) fn read(
    input: &mut impl Read,
    binding: &blake3::Hasher,
    domain: &Domain,
    start: u64,
    end: u64,
) -> io::Result<(Span, E)> {
    if start % ALIGN as u64 != 0 || end.saturating_sub(start) < ALIGN as u64 {
        return Err(invalid());
    }
    let mut header = [0; HEADER];
    input.read_exact(&mut header)?;
    let n = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    if n > wire::ENTRY_LIMIT {
        return Err(invalid());
    }
    let next = next(start, n)?;
    if next > end {
        return Err(invalid());
    }
    let mut raw = vec![0; n];
    input.read_exact(&mut raw)?;
    let mut pad = [0; ALIGN];
    input.read_exact(&mut pad[..padding(n)])?;
    if pad != ZERO || digest(binding, &raw).as_bytes() != &header[4..] {
        return Err(invalid());
    }
    let e = wire::decode_entry(domain, &raw)?;
    Ok((
        Span {
            id: e.log_id,
            start,
            end: next,
        },
        e,
    ))
}

pub(super) fn entry_at(
    file: &mut File,
    b: &Boundary,
    binding: &blake3::Hasher,
    row: Span,
) -> io::Result<E> {
    file.seek(SeekFrom::Start(row.start))?;
    let (observed, e) = read(file, binding, &b.domain, row.start, row.end)?;
    if observed.id != row.id || observed.end != row.end {
        return Err(invalid());
    }
    Ok(e)
}
