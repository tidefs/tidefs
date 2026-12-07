// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Presentation of byte sizes in operator reports, never for machine output.

use alloc::format;
use core::fmt;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ByteUnits {
    Raw,
    #[default]
    Binary,
    Decimal,
}

impl ByteUnits {
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Binary)
    }

    pub const fn display(self, bytes: u64) -> impl fmt::Display {
        ByteSize { bytes, units: self }
    }
}

struct ByteSize {
    bytes: u64,
    units: ByteUnits,
}

impl fmt::Display for ByteSize {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (base, suffixes) = match self.units {
            ByteUnits::Raw => return self.bytes.fmt(out),
            ByteUnits::Binary => (1024, ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"]),
            ByteUnits::Decimal => (1000, ["B", "kB", "MB", "GB", "TB", "PB", "EB"]),
        };
        let bytes = u128::from(self.bytes);
        let mut unit = 0;
        let mut scale = 1;
        while unit + 1 < suffixes.len() && bytes >= scale * base {
            unit += 1;
            scale *= base;
        }
        if unit == 0 {
            return out.pad(&format!("{} B", self.bytes));
        }
        let mut tenths = (bytes * 10 + scale / 2) / scale;
        if tenths >= base * 10 && unit + 1 < suffixes.len() {
            unit += 1;
            tenths = 10;
        }
        let whole = tenths / 10;
        let fraction = tenths % 10;
        let suffix = suffixes[unit];
        if fraction == 0 {
            out.pad(&format!("{whole} {suffix}"))
        } else {
            out.pad(&format!("{whole}.{fraction} {suffix}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_units_scale_and_round_without_losing_raw_precision() {
        assert_eq!(format!("{}", ByteUnits::default().display(0)), "0 B");
        assert_eq!(format!("{}", ByteUnits::Binary.display(1000)), "1000 B");
        assert_eq!(format!("{}", ByteUnits::Binary.display(1536)), "1.5 KiB");
        assert_eq!(format!("{}", ByteUnits::Binary.display(1_048_575)), "1 MiB");
        assert_eq!(format!("{:>9}", ByteUnits::Decimal.display(1536)), "   1.5 kB");
        assert_eq!(format!("{}", ByteUnits::Decimal.display(1_000_000)), "1 MB");
        assert_eq!(format!("{}", ByteUnits::Raw.display(u64::MAX)), "18446744073709551615");
        assert_eq!(format!("{}", ByteUnits::Binary.display(u64::MAX)), "16 EiB");
    }
}
