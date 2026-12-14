// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::{
    content::PreparedFileChunks, content_chunk_size, encoding, ContentCompressionAlgorithm,
    ContentCompressionPolicy,
};
use std::borrow::Cow;
use tidefs_local_object_store::pool::foreground_write_service_probe::{Codec, WRITE_BYTES};

pub struct WriteContract {
    base: InodeRecord,
    policy: ContentCompressionPolicy,
}

pub struct VerifiedPreparation {
    contract: WriteContract,
    payload: Vec<u8>,
    algorithm: ContentCompressionAlgorithm,
}

pub fn encode_body(codec: Codec, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let invalid = || std::io::Error::other("invalid shared write codec parameters");
    let policy = ContentCompressionPolicy {
        algorithm: ContentCompressionAlgorithm::from_u16(codec.algorithm).ok_or_else(invalid)?,
        level: codec.level,
        min_savings_bytes: usize::try_from(codec.min_savings).map_err(|_| invalid())?,
    };
    let encoded = encoding::prepare_chunk_payload(bytes, &policy).map_err(std::io::Error::other)?;
    let mut result = Vec::with_capacity(2 + encoded.stored.len());
    result.extend_from_slice(&encoded.algorithm.as_u16().to_le_bytes());
    result.extend_from_slice(&encoded.stored);
    Ok(result)
}

impl WriteContract {
    pub fn codec(&self) -> Codec {
        Codec {
            algorithm: self.policy.algorithm.as_u16(),
            level: self.policy.level,
            min_savings: self.policy.min_savings_bytes as u64,
        }
    }

    pub fn verify(self, original: &[u8], mut result: Vec<u8>) -> Result<VerifiedPreparation> {
        if original.len() != WRITE_BYTES
            || original.iter().all(|&b| b == 0)
            || result.len() < 3
            || result.len() > WRITE_BYTES + 2
        {
            return Err(refused("invalid shared write extent"));
        }
        let algorithm = ContentCompressionAlgorithm::from_u16(u16::from_le_bytes(
            result[..2].try_into().unwrap(),
        ))
        .ok_or_else(|| refused("unknown shared write codec"))?;
        let payload = result.split_off(2);
        let matches = if algorithm == ContentCompressionAlgorithm::None {
            payload == original
        } else if algorithm == self.policy.algorithm
            && payload
                .len()
                .checked_add(self.policy.min_savings_bytes)
                .is_some_and(|size| size < original.len())
        {
            let frame = encoding::PreparedChunkPayload {
                algorithm,
                stored: Cow::Borrowed(&payload),
            }
            .bind(self.base.inode_id, 0, 0);
            encoding::decode_content_chunk_exact(&frame, WRITE_BYTES as u32)?.bytes == original
        } else {
            false
        };
        if !matches {
            return Err(refused(
                "shared write output does not reproduce original bytes",
            ));
        }
        Ok(VerifiedPreparation {
            contract: self,
            payload,
            algorithm,
        })
    }
}

impl PoolDatasetOwner {
    pub fn first_stored_body(&self, inode: InodeId) -> Result<Vec<u8>> {
        let record = self.committed_inode_record(inode)?;
        let crate::content::ContentLayout::Chunked(layout) =
            self.read_committed_content_layout(inode, &record)?
        else {
            return Err(refused("test expected a selected chunked file"));
        };
        let first = crate::content::find_chunk_in_manifest(&layout, 0)
            .ok_or_else(|| refused("test expected a selected first chunk"))?;
        let (bytes, _) = self
            .mounted_content_reader()
            .read_stored_chunk_with_checksum(inode, first)?;
        Ok(encoding::decode_content_chunk_frame(&bytes)?
            .payload
            .to_vec())
    }
}

impl SharedPoolDatasetOwner {
    pub fn capture_shared_write(&self, inode: InodeId) -> Result<WriteContract> {
        let owner = self.borrow();
        owner.ensure_mutation_allowed("capture shared write")?;
        let base = owner.committed_inode_record(inode)?;
        if content_chunk_size() as usize != WRITE_BYTES
            || base.kind() != NodeKind::File
            || base.nlink == 0
            || base.size != 2 * WRITE_BYTES as u64
            || owner.inode(inode)? != base
            || owner.has_buffered_file_state(inode)
            || owner.inode_has_pending_sync_work(inode)
            || !owner.allows_detached_file_encoding()
        {
            return Err(refused(
                "shared write needs a clean file with two complete chunks",
            ));
        }
        if owner
            .read_committed_content_layout(inode, &base)?
            .write_chunk_size() as usize
            != WRITE_BYTES
        {
            return Err(refused("shared write changes the existing chunk geometry"));
        }
        Ok(WriteContract {
            base,
            policy: owner.filesystem.content_compression_policy.clone(),
        })
    }

    /// Use the verified codec body only for the exact accepted dirty extent.
    /// No worker can choose a version, key, storage address, or root.
    pub fn materialize_shared_write(
        &self,
        verified: VerifiedPreparation,
        original: &[u8],
    ) -> Result<()> {
        let inode = verified.contract.base.inode_id;
        self.scoped_file_change_locked(self.lock_selected(), Some(inode), false, false, |owner| {
            owner.ensure_mutation_allowed("materialize shared write")?;
            if owner.filesystem.content_compression_policy != verified.contract.policy
                || owner.filesystem.buffered_write_base_records.get(&inode)
                    != Some(&verified.contract.base)
            {
                return Err(refused("shared write predecessor or codec policy changed"));
            }
            let live = owner.inode(inode)?;
            if live.size != verified.contract.base.size
                || live.data_version == verified.contract.base.data_version
            {
                return Err(refused(
                    "shared write does not bind to accepted inode version",
                ));
            }
            let buffer = owner
                .filesystem
                .write_buffers
                .get(&inode)
                .ok_or_else(|| refused("shared write is not buffered"))?;
            if !buffer.segments().eq(std::iter::once((0, original))) {
                return Err(refused("shared write no longer matches buffered bytes"));
            }
            let encoded = encoding::PreparedChunkPayload {
                algorithm: verified.algorithm,
                stored: Cow::Owned(verified.payload),
            }
            .bind(inode, live.data_version, 0);
            let prepared = PreparedFileChunks::full_first_chunk(&live, encoded, WRITE_BYTES as u32);
            let materialized = owner.flush_write_buffer_with_prepared(inode, Some(prepared))?;
            if !materialized {
                return Err(refused("shared write was not materialized"));
            }
            Ok(())
        })
    }

    pub fn enable_shared_write_zstd(&mut self) -> Result<()> {
        #[cfg(not(feature = "data-policy"))]
        return Err(refused("zstd test policy requires data-policy"));
        #[cfg(feature = "data-policy")]
        {
            let mut owner = self.borrow_mut();
            owner.ensure_mutation_allowed("set shared write test policy")?;
            owner.filesystem.content_compression_policy = ContentCompressionPolicy::zstd_default();
            Ok(())
        }
    }
}
