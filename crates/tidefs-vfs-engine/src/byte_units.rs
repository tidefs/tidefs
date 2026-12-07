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
        DisplayByteSize { bytes, units: self }
    }
}

struct DisplayByteSize {
    bytes: u64,
    units: ByteUnits,
}

impl fmt::Display for DisplayByteSize {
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
    fn byte_sizes_are_exact_and_short_suffixes_follow_selected_units() {
        let size = |text: &str, units| text.parse::<ByteSize>().and_then(|size| size.resolve(units));
        assert_eq!(size("1G", ByteUnits::Binary), Ok(1 << 30));
        assert_eq!(size("1G", ByteUnits::Decimal), Ok(1_000_000_000));
        assert!(size("1G", ByteUnits::Raw).is_err());
        for units in [ByteUnits::Binary, ByteUnits::Decimal, ByteUnits::Raw] {
            assert_eq!(size("1 GiB", units), Ok(1 << 30));
            assert_eq!(size("1 GB", units), Ok(1_000_000_000));
            assert_eq!(size("18446744073709551615", units), Ok(u64::MAX));
        }
        assert_eq!(size("1.5KiB", ByteUnits::Raw), Ok(1536));
        assert!(size("0.1KiB", ByteUnits::Binary).is_err());
        assert!(size("16EiB", ByteUnits::Binary).is_err());
        assert!(size("12..2G", ByteUnits::Binary).is_err());
    }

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

/// An exact size literal. Short suffixes are resolved only after global CLI
/// options have been parsed, so option placement cannot change the result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteSize {
    mantissa: u128,
    denominator: u128,
    prefix: u32,
    units: Option<ByteUnits>,
}

impl core::str::FromStr for ByteSize {
    type Err = &'static str;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let raw = raw.trim().strip_prefix('+').unwrap_or(raw.trim());
        let suffix_start = raw.find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(raw.len());
        let (number, suffix) = raw.split_at(suffix_start);
        let suffix = suffix.trim().to_ascii_lowercase();
        let (prefix, units) = if suffix.is_empty() || suffix == "b" {
            (0, Some(ByteUnits::Raw))
        } else {
            let prefix = b"kmgtpe".iter().position(|&b| b == suffix.as_bytes()[0]);
            let prefix = prefix.ok_or("unknown byte-size suffix (use K through E, KiB through EiB, or kB through EB)")?;
            let units = match &suffix.as_bytes()[1..] {
                b"" => None,
                b"ib" => Some(ByteUnits::Binary),
                b"b" => Some(ByteUnits::Decimal),
                _ => return Err("unknown byte-size suffix (use K through E, KiB through EiB, or kB through EB)"),
            };
            (prefix as u32 + 1, units)
        };
        let (whole, fractional) = number.split_once('.').unwrap_or((number, ""));
        if whole.is_empty()
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !fractional.bytes().all(|b| b.is_ascii_digit())
            || (number.contains('.') && fractional.is_empty())
        {
            return Err("expected a nonnegative byte size such as 4096, 1G, or 1.5GiB");
        }
        let fractional = fractional.trim_end_matches('0');
        let digits = fractional.len().try_into().map_err(|_| "too many fractional digits")?;
        let denominator = 10_u128.checked_pow(digits).ok_or("too many fractional digits")?;
        let extra = if fractional.is_empty() {
            0
        } else {
            fractional.parse::<u128>().map_err(|_| "invalid fractional byte size")?
        };
        let whole = whole.parse::<u64>().map_err(|_| "byte size overflows u64")?;
        let mantissa = u128::from(whole)
            .checked_mul(denominator)
            .and_then(|v| v.checked_add(extra))
            .ok_or("byte size is too large")?;
        Ok(Self { mantissa, denominator, prefix, units })
    }
}

impl ByteSize {
    pub fn resolve(self, default: ByteUnits) -> Result<u64, &'static str> {
        let base: u128 = match self.units.unwrap_or(default) {
            ByteUnits::Raw if self.prefix == 0 => 1,
            ByteUnits::Raw => return Err("a short size suffix needs --units binary or decimal; use an explicit suffix (GiB or GB) with --units raw"),
            ByteUnits::Binary => 1024,
            ByteUnits::Decimal => 1000,
        };
        let mut factor = base.pow(self.prefix);
        let mut denominator = self.denominator;
        // Cancel powers of two and five before multiplying. The denominator
        // is decimal, so this avoids intermediate overflow for exact inputs.
        for prime in [2, 5] {
            while factor % prime == 0 && denominator % prime == 0 {
                factor /= prime;
                denominator /= prime;
            }
        }
        if self.mantissa % denominator != 0 {
            return Err("size must resolve to a whole number of bytes");
        }
        (self.mantissa / denominator)
            .checked_mul(factor)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or("byte size overflows u64")
    }
}
