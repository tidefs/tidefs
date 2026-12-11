// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Allocation-free reader and digest of the ordinary dataset catalog wire image.
use super::blake3;

// Binary Schema family 1, Catalog type 400, v1.0, ExternalPayload tag 4.
pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
    blake3::derive_key("vbfs:fam=1:type=400:ver=1.0:role=4", bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InvalidPath {
    Path,
    Component,
}

pub(crate) fn validate_path(path: &str) -> Result<(), InvalidPath> {
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\0')
        || path.contains("//")
        || path.ends_with('/')
        || path.starts_with('/')
    {
        return Err(InvalidPath::Path);
    }
    if path
        .split('/')
        .any(|component| component.is_empty() || component.len() > 255)
    {
        return Err(InvalidPath::Component);
    }
    Ok(())
}

pub(crate) struct Rows<'a> {
    bytes: &'a [u8],
    pub(crate) remaining: u32,
}

impl<'a> Rows<'a> {
    pub(crate) fn decode(bytes: &'a [u8]) -> Option<Self> {
        if bytes.is_empty() {
            return Some(Self {
                bytes,
                remaining: 0,
            });
        }
        let (payload, checksum) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
        if digest(payload) != checksum {
            return None;
        }
        let (count, body) = payload.split_at_checked(4)?;
        Some(Self {
            bytes: body,
            remaining: u32::from_le_bytes(count.try_into().ok()?),
        })
    }

    pub(crate) fn finished(&self) -> bool {
        self.bytes.is_empty() && self.remaining == 0
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (value, rest) = self.bytes.split_at_checked(len)?;
        self.bytes = rest;
        Some(value)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    fn text(&mut self) -> Option<&'a str> {
        let len = u16::from_le_bytes(self.array()?);
        core::str::from_utf8(self.take(usize::from(len))?).ok()
    }

    pub(crate) fn row(&mut self) -> Option<Row<'a>> {
        self.remaining = self.remaining.checked_sub(1)?;
        let path = self.text()?;
        let parent = if self.byte()? != 0 {
            Some(self.text()?)
        } else {
            None
        };
        let id = self.array()?;
        let kind = self.byte()?;
        let txg = u64::from_le_bytes(self.array()?);
        let flags = u16::from_le_bytes(self.array()?);
        let sync = self.byte()?;
        let lifecycle = self.byte()?;
        let lineage_parent = if self.byte()? != 0 {
            Some(self.array()?)
        } else {
            None
        };
        let published = self.byte()? != 0;
        let lineage_summary = self.array()?;
        let props_len = u32::from_le_bytes(self.array()?);
        let properties = self.take(props_len as usize)?;
        Some(Row {
            path,
            parent,
            id,
            kind,
            txg,
            flags,
            sync,
            lifecycle,
            lineage_parent,
            published,
            lineage_summary,
            properties,
        })
    }
}

pub(crate) struct Row<'a> {
    pub(crate) path: &'a str,
    pub(crate) parent: Option<&'a str>,
    pub(crate) id: [u8; 16],
    pub(crate) kind: u8,
    pub(crate) txg: u64,
    pub(crate) flags: u16,
    pub(crate) sync: u8,
    pub(crate) lifecycle: u8,
    pub(crate) lineage_parent: Option<[u8; 16]>,
    pub(crate) published: bool,
    pub(crate) lineage_summary: [u8; 32],
    pub(crate) properties: &'a [u8],
}
