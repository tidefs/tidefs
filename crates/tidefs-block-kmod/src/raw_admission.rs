// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Negative format probe, not a member parser or an ownership grant. An
//! unrecognized raw device still needs exclusive custody by its operator.
#[path = "../../tidefs-types-pool-label-core/src/pool_label_signature.rs"]
mod pool_label_signature;
use pool_label_signature::{POOL_LABEL_MAGIC, POOL_LABEL_SIZE};

const SECTOR: usize = 512;
const FRAME: u64 = 4096;
const LABEL_AREA: u64 = 1 << 20;
const MEMBER: &[u8; 8] = b"TIDEMEM\0";
const ROOT: &[u8; 8] = b"TIDEROOT";
const FRAME_TAG: &[u8; 8] = b"TIDEFRM\0";
const PACK: &[u8; 8] = b"TIDEPK01";
const INDEX: &[u8; 8] = b"TIDEPXI1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawOpenError {
    Missing,
    Unreadable,
    ReservedFormat,
}

type Sector = [u8; SECTOR];
/// Inspect at most eight sectors on the already opened backing. Do not copy
/// frame bodies onto the kernel stack. Damaged checksums do not remove a
/// recognized signature's veto. A short read is an error, never a zero sector.
pub(super) fn check_raw(
    capacity: u64,
    mut read: impl FnMut(u64, &mut Sector) -> Result<u32, RawOpenError>,
) -> Result<(), RawOpenError> {
    if capacity < SECTOR as u64 || capacity % SECTOR as u64 != 0 {
        return Err(RawOpenError::Unreadable);
    }
    let pool_backup = capacity.checked_sub(POOL_LABEL_SIZE as u64);
    let mut buf = [0; SECTOR];
    let mut inspect = |offset: u64| -> Result<(), RawOpenError> {
        if read(offset, &mut buf)? != SECTOR as u32 {
            return Err(RawOpenError::Unreadable);
        }
        let prefix: &[u8] = &buf[..8];
        let pool_label_position = offset == 0 || Some(offset) == pool_backup;
        if include!("raw_veto.in") {
            return Err(RawOpenError::ReservedFormat);
        }
        Ok(())
    };
    // Pack header and first two pack bodies also occupy these offsets.
    for offset in [0, FRAME, 2 * FRAME] {
        if offset <= capacity - SECTOR as u64 {
            inspect(offset)?;
        }
    }
    if capacity >= 2 * LABEL_AREA + FRAME {
        let backup = capacity - LABEL_AREA;
        for offset in [LABEL_AREA, backup, backup + FRAME, backup + 2 * FRAME] {
            inspect(offset)?;
        }
    }
    if let Some(backup) = pool_backup.filter(|&offset| offset != 0) {
        inspect(backup)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_inconclusive_last_probe_does_not_authorize_the_raw_adapter() {
        let capacity = 2 * LABEL_AREA + FRAME;
        let last = capacity - LABEL_AREA + 2 * FRAME;
        for short in [Ok(7), Err(RawOpenError::Unreadable)] {
            let mut probes = 0;
            assert_eq!(
                check_raw(capacity, |off, _| {
                    probes += 1;
                    if off == last {
                        short
                    } else {
                        Ok(512)
                    }
                }),
                Err(RawOpenError::Unreadable)
            );
            assert_eq!(probes, 7);
        }
    }
}
