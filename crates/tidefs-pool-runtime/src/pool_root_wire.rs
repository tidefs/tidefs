// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Checked framing for the ordinary catalog-bearing Pool root.
use super::blake3;

pub(crate) fn scope_filesystem_key(id: [u8; 16], key: [u8; 32]) -> [u8; 32] {
    if id == [0; 16] {
        return key;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"tidefs.local-filesystem.dataset-object-key.v1");
    hasher.update(&id);
    hasher.update(&key);
    *hasher.finalize().as_bytes()
}

pub(crate) const POOL_ROOT_MAGIC: &[u8; 8] = b"TFSPOOL1";
pub(crate) const POOL_ROOT_VERSION: u16 = 2;
pub(crate) const POOL_ROOT_VERSION_RECLAIM: u16 = 3;
pub(crate) const POOL_ROOT_VERSION_INTENTS: u16 = 4;
pub(crate) const POOL_ROOT_VERSION_INTENT_COVERAGE: u16 = 5;
pub(crate) const INTENT_ROW_BYTES: usize = 56;
pub(crate) const INTENT_COVERAGE_ROW_BYTES: usize = INTENT_ROW_BYTES + 40;
pub(crate) const MAX_INTENT_EXTENTS: usize = 256;
pub(crate) const BINDING_BYTES: usize = 16 + 32 * 3;
const ROW_BYTES: usize = 16 + 1 + 8 + 32 + 32 + 8;

pub(crate) struct Root<'a> {
    #[allow(dead_code)] // Read by the bounded native writer.
    version: u16,
    pub(crate) generation: u64,
    pub(crate) catalog: &'a [u8],
    pub(crate) properties: &'a [u8],
    pub(crate) dataset_roots: &'a [u8],
    pub(crate) reclaim_cursors: &'a [u8],
    pub(crate) replica: Option<&'a [u8]>,
    pub(crate) member_frontiers: &'a [u8],
    pub(crate) reclaim_indexes: &'a [u8],
    #[allow(dead_code)] // Only userspace inspects the extent table.
    pub(crate) intent_extents: &'a [u8],
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], &'static str> {
    let (value, tail) = rest
        .split_at_checked(n)
        .ok_or("Pool-root length fields disagree")?;
    *rest = tail;
    Ok(value)
}
fn read<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], &'static str> {
    Ok(take(rest, N)?.try_into().unwrap())
}
fn take_rows<'a>(rest: &mut &'a [u8], n: usize, width: usize) -> Result<&'a [u8], &'static str> {
    take(
        rest,
        n.checked_mul(width).ok_or("Pool-root length overflow")?,
    )
}

impl<'a> Root<'a> {
    #[allow(dead_code)] // Native consumer intentionally refuses the new version.
    pub(crate) fn decode(bytes: &'a [u8]) -> Result<Self, &'static str> {
        Self::decode_inner(bytes, false)
    }

    #[allow(dead_code)] // Userspace is the only consumer of reserved extents.
    pub(crate) fn decode_with_intents(bytes: &'a [u8]) -> Result<Self, &'static str> {
        Self::decode_inner(bytes, true)
    }

    fn decode_inner(bytes: &'a [u8], allow_intents: bool) -> Result<Self, &'static str> {
        const HEADER: usize = 8 + 2 + 8 + 4 * 5 + 1;
        if bytes.len() < HEADER + 32 || &bytes[..8] != POOL_ROOT_MAGIC {
            return Err("bad Pool-root header");
        }
        let (payload, checksum) = bytes.split_at(bytes.len() - 32);
        if blake3::hash(payload).as_bytes() != checksum {
            return Err("Pool-root checksum mismatch");
        }
        let mut rest = &payload[8..];
        let version = u16::from_le_bytes(read(&mut rest)?);
        if !(matches!(version, POOL_ROOT_VERSION | POOL_ROOT_VERSION_RECLAIM)
            || (allow_intents && matches!(version, POOL_ROOT_VERSION_INTENTS | POOL_ROOT_VERSION_INTENT_COVERAGE)))
        {
            return Err("unsupported Pool-root version");
        }
        let generation = u64::from_le_bytes(read(&mut rest)?);
        let catalog_len = u32::from_le_bytes(read(&mut rest)?) as usize;
        let props_len = u32::from_le_bytes(read(&mut rest)?) as usize;
        let root_count = u32::from_le_bytes(read(&mut rest)?) as usize;
        let cursors = u32::from_le_bytes(read(&mut rest)?) as usize;
        let members = u32::from_le_bytes(read(&mut rest)?) as usize;
        let has_replica = match read::<1>(&mut rest)? {
            [0] => false,
            [1] => true,
            _ => return Err("invalid replicated volume presence"),
        };
        let indexes = if version != POOL_ROOT_VERSION {
            u32::from_le_bytes(read(&mut rest)?) as usize
        } else {
            0
        };
        let has_intent_coverage = version == POOL_ROOT_VERSION_INTENT_COVERAGE;
        let intents = if version == POOL_ROOT_VERSION_INTENTS || has_intent_coverage {
            let count = u32::from_le_bytes(read(&mut rest)?) as usize;
            if !(1..=MAX_INTENT_EXTENTS).contains(&count) {
                return Err("invalid reserved intent extent count");
            }
            count
        } else {
            0
        };
        let root = Self {
            version,
            generation,
            catalog: take(&mut rest, catalog_len)?,
            properties: take(&mut rest, props_len)?,
            dataset_roots: take_rows(&mut rest, root_count, ROW_BYTES)?,
            reclaim_cursors: take_rows(&mut rest, cursors, 80)?,
            replica: if has_replica {
                Some(take(&mut rest, BINDING_BYTES)?)
            } else {
                None
            },
            member_frontiers: take_rows(&mut rest, members, 24)?,
            reclaim_indexes: take_rows(&mut rest, indexes, 48)?,
            intent_extents: take_rows(&mut rest, intents, if has_intent_coverage {
                INTENT_COVERAGE_ROW_BYTES
            } else {
                INTENT_ROW_BYTES
            })?,
        };
        if !rest.is_empty() {
            return Err("Pool-root length fields disagree");
        }
        Ok(root)
    }

    pub(crate) fn datasets(&self) -> impl Iterator<Item = Dataset> + '_ {
        self.dataset_roots
            .chunks_exact(ROW_BYTES)
            .map(Dataset::decode)
    }

    #[allow(dead_code)] // Used by the allocation-bounded kernel projection.
    pub(crate) fn dataset_count(&self) -> usize {
        self.dataset_roots.len() / ROW_BYTES
    }

    #[allow(dead_code)]
    pub(crate) fn dataset(&self, index: usize) -> Option<Dataset> {
        let at = index.checked_mul(ROW_BYTES)?;
        Some(Dataset::decode(
            self.dataset_roots.get(at..at.checked_add(ROW_BYTES)?)?,
        ))
    }

    #[allow(dead_code)] // Only userspace decodes intent extents.
    pub(crate) fn has_intent_coverage(&self) -> bool {
        self.version == POOL_ROOT_VERSION_INTENT_COVERAGE
    }

    /// Compute the two fixed offsets for a same-shape singleton update.
    /// A caller must first check the exact predecessor and catalog access.
    #[allow(dead_code)] // Used by the bounded native writer.
    pub(crate) fn singleton_volume_offsets(&self, index: usize) -> Option<(usize, usize)> {
        if self.version >= POOL_ROOT_VERSION_INTENTS
            || self.replica.is_some()
            || self.member_frontiers.len() != 24
            || self.dataset(index)?.kind != 2
        {
            return None;
        }
        let prefix: usize = if self.version == POOL_ROOT_VERSION {
            39
        } else {
            43
        };
        let start = prefix
            .checked_add(self.catalog.len())?
            .checked_add(self.properties.len())?;
        let row = start.checked_add(index.checked_mul(ROW_BYTES)?)?;
        let frontier = start
            .checked_add(self.dataset_roots.len())?
            .checked_add(self.reclaim_cursors.len())?;
        Some((row, frontier))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Dataset {
    pub(crate) id: [u8; 16],
    pub(crate) kind: u8,
    pub(crate) generation: u64,
    pub(crate) key: [u8; 32],
    pub(crate) digest: [u8; 32],
    pub(crate) reserved: u64,
}

impl Dataset {
    #[allow(dead_code)] // Used by the bounded native writer.
    pub(crate) const LEN: usize = ROW_BYTES;

    pub(crate) fn encode(self) -> [u8; ROW_BYTES] {
        let mut row = [0; ROW_BYTES];
        row[..16].copy_from_slice(&self.id);
        row[16] = self.kind;
        row[17..25].copy_from_slice(&self.generation.to_le_bytes());
        row[25..57].copy_from_slice(&self.key);
        row[57..89].copy_from_slice(&self.digest);
        row[89..97].copy_from_slice(&self.reserved.to_le_bytes());
        row
    }

    fn decode(row: &[u8]) -> Self {
        Self {
            id: row[..16].try_into().unwrap(),
            kind: row[16],
            generation: u64::from_le_bytes(row[17..25].try_into().unwrap()),
            key: row[25..57].try_into().unwrap(),
            digest: row[57..89].try_into().unwrap(),
            reserved: u64::from_le_bytes(row[89..97].try_into().unwrap()),
        }
    }
}
