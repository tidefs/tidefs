// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Copy-on-write allocation pages. Only the canonical Pool root selects an index.
use super::*;

pub(super) const MAGIC: &[u8; 8] = b"TFSBDIR1";
const GROUP_MAGIC: &[u8; 8] = b"TFSBGRP1";
const HEADER: usize = 8 + 16 + 16 + 8 + 8;
const GROUP_HEADER: usize = 8 + 2 + 2;
const GROUP_ROW: usize = 2 + 1 + 8 * 3 + 32 * 2;
const GROUP_SLOTS: u16 = LEGACY_SLOTS;
const LIVE: u8 = 1;
const RETAINED: u8 = 2;
type Digest = [u8; 32];

type PreparedDirectory = (Directory, Digest, Vec<(ObjectKey, Vec<u8>)>);

#[derive(Debug)]
pub(crate) struct Directory {
    index_witness: Option<RawReceiptIdentity>,
    groups: BTreeMap<u16, Group>,
}

#[derive(Debug)]
struct Group {
    digest: Digest,
    witness: Option<RawReceiptIdentity>,
    rows: Arc<[Row]>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Row {
    body: Body,
    ownership: u8,
}

fn index_rows(pool: &Pool, bytes: &[u8]) -> Result<Vec<(u16, Digest)>> {
    let (member, range) = pool.trial_body_group()?.ok_or_else(invalid)?;
    let slots = slots_in_detached_range(&range).ok_or_else(invalid)?;
    if slots <= GROUP_SLOTS || bytes.len() != HEADER + usize::from(slots / GROUP_SLOTS) * 32
        || !bytes.starts_with(MAGIC)
    {
        return Err(invalid());
    }
    let mut at = MAGIC.len();
    if take_array::<16>(bytes, &mut at)? != pool.pool_guid()
        || take_array::<16>(bytes, &mut at)? != member
        || take_u64(bytes, &mut at)? != range.start || take_u64(bytes, &mut at)? != range.end
    {
        return Err(invalid());
    }
    Ok(bytes[at..].chunks_exact(32).enumerate().filter_map(|(group, digest)| {
        let digest: Digest = digest.try_into().unwrap();
        (digest != [0; 32]).then_some((group as u16, digest))
    }).collect())
}

pub(crate) fn group_keys(pool: &Pool, bytes: &[u8]) -> Result<Vec<ObjectKey>> {
    if !bytes.starts_with(MAGIC) { return Ok(Vec::new()); }
    Ok(index_rows(pool, bytes)?.into_iter().map(|(_, digest)| page_key(&digest)).collect())
}

impl Directory {
    pub(super) fn decode(pool: &Pool, digest: Digest, bytes: &[u8]) -> Result<(Self, Page)> {
        let mut page = Page::empty(pool)?;
        page.file = true;
        let mut groups = BTreeMap::new();
        for (index, digest) in index_rows(pool, bytes)? {
            let bytes = load_checked(pool, digest)?;
            let rows = decode_group(index, &bytes)?;
            for row in &rows {
                let slot = u64::from(row.body.slot);
                if row.ownership & LIVE != 0 { page.live.insert(slot, row.body); }
                if row.ownership & RETAINED != 0 { page.retained.insert(slot, row.body); }
            }
            groups.insert(index, Group { digest, rows: rows.into(), witness: witness(pool, digest) });
        }
        // Validate aliases across pages before a caller can admit reuse.
        page.occupied()?;
        page.file_bodies()?;
        Ok((Self { groups, index_witness: witness(pool, digest) }, page))
    }

    pub(super) fn prepare(pool: &Pool, page: &Page, prior: Option<&Self>, prior_digest: Option<Digest>)
        -> Result<PreparedDirectory>
    {
        let mut rows_by_group = BTreeMap::<u16, Vec<Row>>::new();
        for (slot, body) in page.occupied()? {
            let key = u64::from(slot);
            let ownership = u8::from(page.live.contains_key(&key)) * LIVE
                | u8::from(page.retained.contains_key(&key)) * RETAINED;
            rows_by_group.entry(slot / GROUP_SLOTS).or_default().push(Row { body, ownership });
        }
        Self::prepare_groups(pool, page, prior, prior_digest, rows_by_group, false)
    }

    pub(super) fn prepare_live_edits(&self, pool: &Pool, page: &Page, prior_digest: Digest,
        edits: &[(Body, bool)],
    ) -> Result<PreparedDirectory> {
        let mut changed = BTreeMap::<u16, Vec<Row>>::new();
        for &(body, live) in edits {
            let group = body.slot / GROUP_SLOTS;
            let rows = changed.entry(group).or_insert_with(|| self.groups.get(&group)
                .map_or_else(Vec::new, |old| old.rows.to_vec()));
            match rows.binary_search_by_key(&body.slot, |row| row.body.slot) {
                Ok(i) if rows[i] == (Row { body, ownership: LIVE }) => {
                    if !live { rows.remove(i); }
                }
                Err(i) if live => rows.insert(i, Row { body, ownership: LIVE }),
                Err(_) => (), // A pending body absent from the new root is discarded.
                _ => return Err(invalid()),
            }
        }
        Self::prepare_groups(pool, page, Some(self), Some(prior_digest), changed, true)
    }

    fn prepare_groups(pool: &Pool, page: &Page, prior: Option<&Self>, prior_digest: Option<Digest>,
        mut rows_by_group: BTreeMap<u16, Vec<Row>>, delta: bool,
    ) -> Result<PreparedDirectory> {
        let mut index = Vec::with_capacity(HEADER + usize::from(page.slots / GROUP_SLOTS) * 32);
        index.extend_from_slice(MAGIC);
        index.extend_from_slice(&page.pool);
        index.extend_from_slice(&page.member);
        index.extend_from_slice(&page.range.start.to_le_bytes());
        index.extend_from_slice(&page.range.end.to_le_bytes());
        let mut groups = BTreeMap::new();
        let mut entries = Vec::new();
        for group in 0..page.slots / GROUP_SLOTS {
            let old = prior.and_then(|p| p.groups.get(&group));
            let (digest, evidence, rows) = match rows_by_group.remove(&group) {
                None if delta && old.is_some() => {
                    let old = old.unwrap();
                    (old.digest, check_inherited(pool, old.digest, old.witness)?, Arc::clone(&old.rows))
                }
                Some(rows) if old.is_some_and(|old| &*old.rows == rows.as_slice()) => {
                    let old = old.unwrap();
                    (old.digest, check_inherited(pool, old.digest, old.witness)?, Arc::clone(&old.rows))
                }
                Some(rows) if !rows.is_empty() => {
                    let bytes = encode_group(group, &rows);
                    let digest = *blake3::hash(&bytes).as_bytes();
                    if digest == [0; 32] { return Err(invalid()); }
                    entries.push((page_key(&digest), bytes));
                    (digest, None, rows.into())
                }
                _ => {
                    index.extend_from_slice(&[0; 32]);
                    continue;
                }
            };
            index.extend_from_slice(&digest);
            groups.insert(group, Group { digest, witness: evidence, rows });
        }
        let digest = *blake3::hash(&index).as_bytes();
        let index_witness = if Some(digest) == prior_digest {
            check_inherited(pool, digest, prior.and_then(|p| p.index_witness))?
        } else {
            entries.push((page_key(&digest), index));
            None
        };
        Ok((Self { groups, index_witness }, digest, entries))
    }

    pub(super) fn selected(&mut self, pool: &Pool, index: Digest, written: &[(ObjectKey, Vec<u8>)]) {
        // Refresh only entries this publication passed through strict batch
        // verification. A relocation alone must not bless an inherited pair.
        let written: BTreeSet<_> = written.iter().map(|(key, _)| *key).collect();
        if written.contains(&page_key(&index)) { self.index_witness = witness(pool, index); }
        for group in self.groups.values_mut() {
            if written.contains(&page_key(&group.digest)) { group.witness = witness(pool, group.digest); }
        }
    }
}

fn witness(pool: &Pool, digest: Digest) -> Option<RawReceiptIdentity> {
    pool.raw_receipt_identity(DeviceIoClass::Data, page_key(&digest))
}

fn check_inherited(pool: &Pool, digest: Digest, checked: Option<RawReceiptIdentity>)
    -> Result<Option<RawReceiptIdentity>>
{
    let current = witness(pool, digest);
    if current.is_none() || current != checked { load_checked(pool, digest)?; }
    Ok(current)
}

fn encode_group(group: u16, rows: &[Row]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(GROUP_HEADER + rows.len() * GROUP_ROW);
    bytes.extend_from_slice(GROUP_MAGIC);
    bytes.extend_from_slice(&group.to_le_bytes());
    bytes.extend_from_slice(&(rows.len() as u16).to_le_bytes());
    for &Row { body, ownership } in rows {
        bytes.extend_from_slice(&body.slot.to_le_bytes());
        bytes.push(ownership);
        for field in [body.birth, body.len, body.sum] { bytes.extend_from_slice(&field.to_le_bytes()); }
        bytes.extend_from_slice(body.key.as_bytes());
        bytes.extend_from_slice(&body.digest);
    }
    bytes
}

fn decode_group(group: u16, bytes: &[u8]) -> Result<Vec<Row>> {
    if !bytes.starts_with(GROUP_MAGIC) { return Err(invalid()); }
    let mut at = GROUP_MAGIC.len();
    if take_u16(bytes, &mut at)? != group { return Err(invalid()); }
    let count = take_u16(bytes, &mut at)?;
    if !(1..=GROUP_SLOTS).contains(&count) || bytes.len() != GROUP_HEADER + usize::from(count) * GROUP_ROW {
        return Err(invalid());
    }
    let mut rows = Vec::<Row>::with_capacity(usize::from(count));
    for _ in 0..count {
        let slot = take_u16(bytes, &mut at)?;
        let [ownership] = take_array(bytes, &mut at)?;
        if slot / GROUP_SLOTS != group || !(1..=(LIVE | RETAINED)).contains(&ownership)
            || rows.last().is_some_and(|row| row.body.slot >= slot)
        {
            return Err(invalid());
        }
        let body = Body { slot, birth: take_u64(bytes, &mut at)?, len: take_u64(bytes, &mut at)?,
            sum: take_u64(bytes, &mut at)?, key: ObjectKey::from_bytes32(take_array(bytes, &mut at)?),
            digest: take_array(bytes, &mut at)? };
        rows.push(Row { body, ownership });
    }
    Ok(rows)
}
