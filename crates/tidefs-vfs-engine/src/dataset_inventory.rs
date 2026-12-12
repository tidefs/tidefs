// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Human-readable dataset inventory shared by local and live-owner reports.

use crate::ByteUnits;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

pub struct DatasetInventoryRow<'a> {
    pub name: String,
    pub kind: String,
    pub used: Option<u64>,
    pub available: Option<u64>,
    pub last_observed: bool,
    pub mountpoint: Option<&'a str>,
}

/// Align labels to the left, byte sizes to the right, and keep paths intact.
pub fn dataset_inventory_table<'a>(
    rows: impl IntoIterator<Item = DatasetInventoryRow<'a>>,
    units: ByteUnits,
) -> String {
    let headers = ["NAME", "TYPE", "USED", "AVAILABLE"];
    let mut widths = headers.map(str::len);
    let rows: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let size = |bytes: Option<u64>| {
                bytes.map_or_else(|| "-".into(), |bytes| {
                    let mut text = units.display(bytes).to_string();
                    if row.last_observed {
                        text.insert(0, '~');
                    }
                    text
                })
            };
            let cells = [row.name, row.kind, size(row.used), size(row.available)];
            for (width, cell) in widths.iter_mut().zip(&cells) {
                *width = (*width).max(cell.chars().count());
            }
            (cells, row.mountpoint.unwrap_or("-"))
        })
        .collect();
    let mut out = String::new();
    let [name, kind, used, available] = widths;
    let write_row = |out: &mut String, [n, k, u, a]: [&str; 4], m: &str| {
        let _ = write!(out, "{n:<name$}  {k:<kind$}  {u:>used$}  {a:>available$}  {m}");
    };
    write_row(&mut out, headers, "MOUNTPOINT");
    for (cells, mountpoint) in &rows {
        out.push('\n');
        write_row(&mut out, cells.each_ref().map(String::as_str), mountpoint);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dataset_inventory_aligns_long_names_and_twenty_digit_counts() {
        let text = dataset_inventory_table([
            DatasetInventoryRow {
                name: "tank".into(), kind: "filesystem".into(), used: Some(0),
                available: Some(u64::MAX), last_observed: false, mountpoint: Some("/mnt/tank"),
            },
            DatasetInventoryRow {
                name: "tank/a-dataset-name-longer-than-the-old-column-width/volume".into(),
                kind: "volume".into(), used: None, available: None, last_observed: false, mountpoint: None,
            },
        ], ByteUnits::Raw);
        let mut lines = text.lines();
        let header = lines.next().unwrap();
        let root = lines.next().unwrap();
        let child = lines.next().unwrap();
        let mount_column = header.find("MOUNTPOINT").unwrap();
        assert_eq!(root.find("filesystem"), header.find("TYPE"));
        assert_eq!(child.rfind("volume"), header.find("TYPE"));
        assert_eq!(root.find("/mnt/tank"), Some(mount_column));
        assert_eq!(&child[mount_column..], "-");
        assert!(root[..mount_column].ends_with("18446744073709551615  "));
    }
}
