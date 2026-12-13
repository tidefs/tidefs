// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Recognition of a guarded raw member. The legacy shared decoder still
//! refuses this magic. Recognition grants no access to the log.

use super::{raw_receipt_wire, RECORD_HEADER_LEN_U64};
use crate::{device_layout::MIN_SEGMENT_SIZE_BYTES, pool_label::POOL_LABEL_SIZE};

const MAGIC: [u8; 8] = *b"TFSBLK3\0";
const VERSION: u32 = 3;
pub(super) const HEADER_BYTES: usize = raw_receipt_wire::FORMAT_HEADER_LEN as usize;
const DIGEST_AT: usize = 48;
pub(super) const GUARD_BYTES: u64 = 4096;
const MIN_LOG_END: u64 = raw_receipt_wire::DATA_START + MIN_SEGMENT_SIZE_BYTES + RECORD_HEADER_LEN_U64;

pub(super) fn recognizes(header: &[u8; HEADER_BYTES]) -> bool {
    recognizes_magic(header[..8].try_into().unwrap())
}

pub(super) fn recognizes_magic(magic: &[u8; 8]) -> bool {
    *magic == MAGIC
}

fn digest(header: &[u8]) -> [u8; 32] {
    blake3::derive_key("TideFS guarded raw member header v3", header)
}

pub(super) fn validate(header: &[u8; HEADER_BYTES]) -> Result<raw_receipt_wire::BlockStoreIdentity, &'static str> {
    if !recognizes(header)
        || header[8..12] != VERSION.to_le_bytes()
        || header[12..16] != (HEADER_BYTES as u32).to_le_bytes()
    {
        return Err("guarded raw member header has incompatible magic, version or size");
    }
    if header[DIGEST_AT..] != digest(&header[..DIGEST_AT]) {
        return Err("guarded raw member header checksum mismatch");
    }
    if header[16..32] == [0; 16] || header[32..48] == [0; 16] {
        return Err("guarded raw member header has a missing Pool or member identity");
    }
    Ok(raw_receipt_wire::BlockStoreIdentity {
        pool_guid: header[16..32].try_into().unwrap(),
        device_guid: header[32..48].try_into().unwrap(),
    })
}

/// Byte geometry only. Provisioning must also establish that the backing
/// offset and carrier write unit isolate this range from the trailing label.
pub(super) fn guard_range(capacity: u64) -> Result<std::ops::Range<u64>, &'static str> {
    let label = capacity.checked_sub(POOL_LABEL_SIZE as u64)
        .ok_or("guarded raw member capacity is too small")?;
    let start = label.checked_sub(GUARD_BYTES)
        .filter(|start| *start >= MIN_LOG_END)
        .ok_or("guarded raw member capacity is too small")?;
    if label % GUARD_BYTES != 0 {
        return Err("guarded raw member trailing label is not 4 KiB aligned");
    }
    Ok(start..label)
}

/// A checked 4 KiB guard range in the coordinates reported by Linux. Even
/// a block parent may have an unverified mapping behind it. This result is
/// diagnostic only; it cannot qualify a carrier or authorize writes.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct ReportedGuardGeometry {
    pub member: tidefs_pool_scan::LinuxBlockGeometry,
    pub member_guard: std::ops::Range<u64>,
    pub backing_guard: std::ops::Range<u64>,
}

/// Check the reported geometry without reading or writing member contents.
/// Hold the descriptor and keep its geometry stable throughout the probe.
#[cfg(target_os = "linux")]
pub fn probe_guarded_block_geometry(
    file: &std::fs::File,
    capacity_bytes: u64,
) -> std::io::Result<ReportedGuardGeometry> {
    let invalid = |reason| std::io::Error::new(std::io::ErrorKind::InvalidData, reason);
    let member_guard = guard_range(capacity_bytes).map_err(invalid)?;
    let member = tidefs_pool_scan::linux_block_geometry(file, capacity_bytes)?;
    let logical = u32::try_from(member.logical_bytes).unwrap_or(0);
    let physical = member.physical_bytes;
    let fits = |unit: u32| unit.is_power_of_two() && u64::from(unit) <= GUARD_BYTES;
    if !fits(logical) || !fits(physical) || logical > physical || member.alignment_offset != 0 {
        return Err(invalid("reported block units or alignment do not fit the guard"));
    }
    let start = member.start.checked_add(member_guard.start)
        .ok_or_else(|| invalid("guard backing offset overflows"))?;
    let end = member.start.checked_add(member_guard.end)
        .filter(|&end| end <= member.end)
        .ok_or_else(|| invalid("guard leaves the backing range"))?;
    if member.start % GUARD_BYTES != 0 || start % GUARD_BYTES != 0 || end % GUARD_BYTES != 0 {
        return Err(invalid("guard is not 4 KiB aligned on its backing"));
    }
    Ok(ReportedGuardGeometry { member, member_guard, backing_guard: start..end })
}

#[cfg(test)]
pub(super) fn encode_fixture(identity: raw_receipt_wire::BlockStoreIdentity) -> [u8; HEADER_BYTES] {
    let mut bytes = [0; HEADER_BYTES];
    bytes[..8].copy_from_slice(&MAGIC);
    bytes[8..12].copy_from_slice(&VERSION.to_le_bytes());
    bytes[12..16].copy_from_slice(&(HEADER_BYTES as u32).to_le_bytes());
    bytes[16..32].copy_from_slice(&identity.pool_guid);
    bytes[32..DIGEST_AT].copy_from_slice(&identity.device_guid);
    let checksum = digest(&bytes[..DIGEST_AT]);
    bytes[DIGEST_AT..].copy_from_slice(&checksum);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn reported_guard_geometry_rejects_misaligned_loop_backing() {
        use std::{fs::File, io::ErrorKind};
        use tidefs_pool_scan::LinuxRangeBacking;

        let capacity = 64 << 20;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member.img");
        File::create(&path).unwrap().set_len(capacity).unwrap();
        let regular = File::open(path).unwrap();
        assert_eq!(probe_guarded_block_geometry(&regular, capacity).unwrap_err().kind(), ErrorKind::InvalidInput);

        let Some(aligned) = std::env::var_os("TIDEFS_TEST_GUARD_GEOMETRY_ALIGNED") else {
            return;
        };
        let misaligned = std::env::var_os("TIDEFS_TEST_GUARD_GEOMETRY_MISALIGNED")
            .expect("paired misaligned loop fixture");
        let aligned = File::open(aligned).unwrap();
        let misaligned = File::open(misaligned).unwrap();
        let fits = probe_guarded_block_geometry(&aligned, capacity).unwrap();
        assert!(matches!(fits.member.backing, LinuxRangeBacking::File(..)));
        assert_eq!(fits.member.start, GUARD_BYTES);
        assert_eq!(fits.backing_guard, fits.member_guard.start + GUARD_BYTES..fits.member_guard.end + GUARD_BYTES);
        assert_eq!(probe_guarded_block_geometry(&aligned, capacity - GUARD_BYTES).unwrap_err().to_string(),
            "could not confirm retained block capacity");

        let observed = tidefs_pool_scan::linux_block_geometry(&misaligned, capacity).unwrap();
        assert!(matches!(observed.backing, LinuxRangeBacking::File(..)));
        assert_eq!(observed.start, 512);
        let refusal = probe_guarded_block_geometry(&misaligned, capacity).unwrap_err();
        assert_eq!(refusal.kind(), ErrorKind::InvalidData);
        assert!(refusal.to_string().contains("align"));
        println!("reported aligned geometry: {fits:?}; misaligned geometry: {observed:?}; refusal: {refusal}");
    }

    #[test]
    fn guarded_tail_geometry_keeps_the_log_minimum_and_trailing_label() {
        let aligned_end = MIN_LOG_END.next_multiple_of(GUARD_BYTES);
        let capacity = aligned_end + GUARD_BYTES + POOL_LABEL_SIZE as u64;
        assert_eq!(guard_range(capacity), Ok(aligned_end..aligned_end + GUARD_BYTES));
        assert!(guard_range(capacity - GUARD_BYTES).is_err());
        assert!(guard_range(capacity + 1).is_err());
        assert!(guard_range(0).is_err());
        let largest_aligned = u64::MAX & !(GUARD_BYTES - 1);
        assert_eq!(guard_range(largest_aligned).unwrap().end, largest_aligned - POOL_LABEL_SIZE as u64);
    }
}
