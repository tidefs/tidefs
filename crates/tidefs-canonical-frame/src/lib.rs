// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![no_std]
#![forbid(unsafe_code)]

//! Immutable storage frames, format 1. A verified frame is not a storage receipt.
//! A reader must get the expected reference from an independently trusted manifest.

pub const FRAME_BYTES: usize = 4096;
pub const HEADER_BYTES: usize = 64;
pub const MAX_PAYLOAD: usize = FRAME_BYTES - HEADER_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Data,
    Metadata,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ObjectId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DatasetId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameKey {
    pub kind: Kind,
    pub object: ObjectId,
    pub version: u64,
    pub ordinal: u64,
    pub dataset: DatasetId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameRef {
    pub key: FrameKey,
    pub payload_len: u32,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameError {
    WrongFrameSize,
    PayloadTooLarge,
    HeaderMismatch,
    NonzeroPadding,
    DigestMismatch,
}

mod codec;
pub use codec::{encode_into, verify};
