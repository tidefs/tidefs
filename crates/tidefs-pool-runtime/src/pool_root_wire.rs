// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Checked framing for the ordinary catalog-bearing Pool root.
use super::blake3;

pub(crate) const POOL_ROOT_MAGIC: &[u8; 8] = b"TFSPOOL1";
pub(crate) const POOL_ROOT_VERSION: u16 = 2;
pub(crate) const POOL_ROOT_VERSION_RECLAIM: u16 = 3;
pub(crate) const BINDING_BYTES: usize = 16 + 32 * 3;
// Pool/member/dataset IDs; ten counters; five digests; six extents.
pub(crate) const INGEST_RETIREMENT_BYTES: usize = 16 * 3 + 8 * 10 + 32 * 5 + 16 * 6;
pub(crate) const INGEST_RETIREMENT: u8 = 4;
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
    #[allow(dead_code)] // Only userspace currently admits an external pack directory.
    pub(crate) pack_directory: Option<&'a [u8]>,
    pub(crate) ingest_retirement: Option<&'a [u8]>,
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
    #[allow(dead_code)] // Used by native admission without pack custody.
    pub(crate) fn decode(bytes: &'a [u8]) -> Result<Self, &'static str> {
        Self::decode_layout(bytes, false)
    }

    #[allow(dead_code)] // The native consumer does not admit pack-backed pools.
    pub(crate) fn decode_layout(bytes: &'a [u8], packs: bool) -> Result<Self, &'static str> {
        Self::decode_with_authority(bytes, packs, false)
    }

    #[allow(dead_code)] // Only userspace has the retained reclaim inspector.
    pub(crate) fn decode_reclaimed(bytes: &'a [u8]) -> Result<Self, &'static str> {
        let root = Self::decode_with_authority(bytes, false, true)?;
        if root.ingest_retirement.is_none() {
            return Err("reclaimed Pool root lacks its ingest retirement record");
        }
        Ok(root)
    }

    fn decode_with_authority(bytes: &'a [u8], packs: bool, reclaim: bool) -> Result<Self, &'static str> {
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
        if !matches!(version, POOL_ROOT_VERSION | POOL_ROOT_VERSION_RECLAIM) {
            return Err("unsupported Pool-root version");
        }
        let generation = u64::from_le_bytes(read(&mut rest)?);
        let catalog_len = u32::from_le_bytes(read(&mut rest)?) as usize;
        let props_len = u32::from_le_bytes(read(&mut rest)?) as usize;
        let root_count = u32::from_le_bytes(read(&mut rest)?) as usize;
        let cursors = u32::from_le_bytes(read(&mut rest)?) as usize;
        let members = u32::from_le_bytes(read(&mut rest)?) as usize;
        let [flags] = read::<1>(&mut rest)?;
        if flags == INGEST_RETIREMENT && !reclaim {
            return Err("selected Pool root requires verified ingest retirement");
        }
        if !matches!(flags, 0 | 1 | 2 | INGEST_RETIREMENT) || (flags == 2 && !packs) {
            return Err("unsupported Pool-root authority");
        }
        let indexes = if version == POOL_ROOT_VERSION_RECLAIM {
            u32::from_le_bytes(read(&mut rest)?) as usize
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
            replica: if flags == 1 {
                Some(take(&mut rest, BINDING_BYTES)?)
            } else {
                None
            },
            member_frontiers: take_rows(&mut rest, members, 24)?,
            reclaim_indexes: take_rows(&mut rest, indexes, 48)?,
            pack_directory: if flags == 2 {
                if rest.is_empty() || rest.len() > 4096 {
                    return Err("invalid Pool pack directory length");
                }
                Some(core::mem::take(&mut rest))
            } else {
                None
            },
            ingest_retirement: if flags == INGEST_RETIREMENT {
                Some(take(&mut rest, INGEST_RETIREMENT_BYTES)?)
            } else {
                None
            },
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

    /// The non-target authority of a same-shape singleton update is unchanged.
    /// A valid target row and monotone selected ancestry are caller checks.
    #[allow(dead_code)] // Used by the bounded native writer.
    pub(crate) fn same_singleton_siblings(&self, older: &Self, target: [u8; 16]) -> bool {
        self.version == older.version
            && self.catalog == older.catalog
            && self.properties == older.properties
            && self.reclaim_indexes == older.reclaim_indexes
            && self.reclaim_cursors == older.reclaim_cursors
            && self.ingest_retirement.is_none()
            && older.ingest_retirement.is_none()
            && self.replica.is_none()
            && older.replica.is_none()
            && self.pack_directory.is_none()
            && older.pack_directory.is_none()
            && self.member_frontiers.len() == 24
            && older.member_frontiers.len() == 24
            && self.member_frontiers[..16] == older.member_frontiers[..16]
            && self.dataset_count() == older.dataset_count()
            && self.dataset_roots.chunks_exact(ROW_BYTES)
                .zip(older.dataset_roots.chunks_exact(ROW_BYTES))
                .all(|(live, prior)| live == prior || (live[..16] == target && prior[..16] == target))
    }

    /// Compute the two fixed offsets for a same-shape singleton update.
    /// A caller must first check the exact predecessor and catalog access.
    #[allow(dead_code)] // Used by the bounded native writer.
    pub(crate) fn singleton_dataset_offsets(
        &self,
        index: usize,
        kind: u8,
    ) -> Option<(usize, usize)> {
        if self.replica.is_some()
            || self.ingest_retirement.is_some()
            || self.member_frontiers.len() != 24
            || !matches!(kind, 1 | 2)
            || self.dataset(index)?.kind != kind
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

    pub(crate) fn decode(row: &[u8]) -> Self {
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
