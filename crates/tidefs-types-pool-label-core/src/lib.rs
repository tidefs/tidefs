// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

//! PoolLabelV1 on-device label type, PoolState/DeviceClass enums, and
//! BLAKE3-256 encode/decode with checksum verification.
//!
//! Implements the label format summarized by
//! [`docs/POOL_IMPORT_EXPORT_DEVICE_TOPOLOGY_DESIGN.md`].
//!
//! # Label layout
//!
//! Each device carries two copies of the label:
//! - Label 0 at offset 0 (first 256 KiB of device)
//! - Label 1 at offset `capacity - 256 KiB` (last 256 KiB of device)
//!
//! Each copy is self-contained and independently verifiable.

use blake3;
mod label_wire;
pub use label_wire::*;
