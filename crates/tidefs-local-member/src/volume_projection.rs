// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{chunk_len, Dataset, DatasetId, Error, FramePlacement, MemberReader, PoolView, Volume};
use tidefs_canonical_frame::FrameRef;

/// The immutable logical map of a recovered volume. Physical references stay
/// private to this member; identical maps can be backed by different members.
pub struct VolumeProjection<'a> {
    reader: &'a MemberReader,
    volume: &'a Volume,
    dataset: DatasetId,
    digest: [u8; 32],
}

impl PoolView<'_> {
    pub fn volume_projection(&self, dataset: DatasetId) -> Result<VolumeProjection<'_>, Error> {
        let Some(Dataset::Volume(volume)) = self.catalog.get(&dataset.0) else {
            return Err(Error::VolumeNotFound);
        };
        let digest = tidefs_canonical_frame::volume_root(
            self.reader.identity.pool,
            dataset,
            volume.capacity,
            volume.chunks.values().map(|p| &p.frame),
        );
        Ok(VolumeProjection {
            reader: self.reader,
            volume,
            dataset,
            digest,
        })
    }
}
impl VolumeProjection<'_> {
    pub fn pool(&self) -> [u8; 16] {
        self.reader.identity.pool
    }
    pub fn dataset(&self) -> DatasetId {
        self.dataset
    }
    pub fn capacity(&self) -> u64 {
        self.volume.capacity
    }
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
    /// None means an authenticated hole within capacity, never unreadable data.
    pub fn chunk(&self, ordinal: u64) -> Result<Option<VolumeChunk<'_>>, Error> {
        chunk_len(self.capacity(), ordinal)?;
        Ok(self.volume.chunks.get(&ordinal).map(|p| VolumeChunk {
            reader: self.reader,
            placement: p,
        }))
    }
}
pub struct VolumeChunk<'a> {
    reader: &'a MemberReader,
    placement: &'a FramePlacement,
}
impl VolumeChunk<'_> {
    pub fn reference(&self) -> FrameRef {
        self.placement.frame
    }
    pub fn read_verified(&self) -> Result<Vec<u8>, Error> {
        self.reader.read_frame(self.placement)
    }
}
