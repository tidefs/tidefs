// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

// Linux dup does not reduce access rights. Capture a read-only description
// of the already-bound member at Store open, never by its mutable backing
// name. Neither the request path nor the worker opens a member pathname.
pub(super) fn retain_reader(member: &File) -> Option<Arc<File>> {
    use rustix::fs::{fcntl_getfl, OFlags};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    let flags = fcntl_getfl(member).ok()?;
    if !flags.intersects(OFlags::WRONLY | OFlags::RDWR | OFlags::PATH | OFlags::DIRECT | OFlags::APPEND) {
        return member.try_clone().ok().map(Arc::new);
    }
    let read = File::open(format!("/proc/self/fd/{}", member.as_raw_fd())).ok()?;
    let (a, b) = (member.metadata().ok()?, read.metadata().ok()?);
    (a.dev() == b.dev() && a.ino() == b.ino() && a.rdev() == b.rdev())
        .then(|| Arc::new(read))
}

impl LocalObjectStore {
    pub(crate) fn hosted_mirror_read_slots_available(&self) -> bool {
        !self.prepublication_tail_verification_deferred && self.prepublication_append_start.is_none()
            && !self.raw_span_transition_uncertain
            && self.raw_receipt_selection.is_some_and(|selection| !selection.needs_repair())
            && self.hosted_read_file.is_some()
    }

    /// The mirror may not infer settled receipt slots from a deferred raw
    /// tail or from a selector with unresolved repair work.
    pub(crate) fn hosted_mirror_read_source(&self) -> Result<Option<RawReadSource>> {
        if !self.hosted_mirror_read_slots_available() {
            return Ok(None);
        }
        Ok(self.raw_read_source()?.filter(|source| source.hosted_file.is_some()))
    }
}

impl RawReadSource {
    pub(crate) fn generation_current(&self) -> bool {
        self.generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK == self.expected
    }

    pub(crate) fn try_hosted_pair(
        &self, key: ObjectKey, receipt: ObjectKey,
    ) -> Result<Option<(ObjectLocation, ObjectLocation)>> {
        let index = self.index.try_read().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => io_error(
                "sample hosted member index", self.path.as_path(), io::ErrorKind::WouldBlock.into(),
            ),
            std::sync::TryLockError::Poisoned(_) => StoreError::InvalidOptions {
                reason: "hosted member index is poisoned",
            },
        })?;
        Ok(index.get(&key).zip(index.get(&receipt))
            .filter(|(payload, copy)| payload.sequence < copy.sequence)
            .map(|(&payload, &copy)| (payload, copy)))
    }
}

impl RawReadLease {
    pub(crate) fn hosted_range(&self, at: ObjectLocation) -> Option<(u64, usize)> {
        debug_assert!(self.held);
        LocalObjectStore::validate_indexed_payload_offset(at).ok()?;
        let len = LocalObjectStore::checked_record_total_len_u64(at.payload_len);
        at.record_offset.checked_add(len).filter(|end| *end <= self.data_end)?;
        Some((at.record_offset, usize::try_from(len).ok()?))
    }

    pub(crate) fn verify_hosted_frame<'a>(
        &self, at: ObjectLocation, frame: &'a [u8],
    ) -> Result<(&'a [u8], IntegrityDigest64)> {
        debug_assert!(self.held);
        let invalid = || StoreError::CorruptHeader {
            segment_id: at.segment_id, offset: at.record_offset,
            reason: "hosted member frame is not the exact indexed plain record",
        };
        let (header_bytes, tail) = frame.split_at_checked(RECORD_HEADER_LEN).ok_or_else(invalid)?;
        let header_bytes = header_bytes.try_into().map_err(|_| invalid())?;
        let (header, range) = LocalObjectStore::decode_indexed_raw_header(
            header_bytes, at, self.data_end, RawFrameFormat::PoolCurrent,
        )?;
        validate_location_header(at, header)?;
        if header.compression_algorithm != 0 || range.end_offset - at.record_offset != frame.len() as u64 {
            return Err(invalid());
        }
        let (payload, mut trailer) = tail.split_at_checked(at.payload_len as usize).ok_or_else(invalid)?;
        verify_stored_record_tail(
            &mut trailer, &self.path, at.segment_id, header, header_bytes, range, payload, Some(at),
        )?;
        Ok((payload, header.payload_checksum))
    }

    /// Leaving the charged counter behind prevents physical reuse for the
    /// rest of this import. The worker's copy of the import claim prevents
    /// takeover while it still has access. No pathname or File is leaked.
    pub(crate) fn abandon_hosted_pin(&mut self) {
        self.held = false;
    }
}
