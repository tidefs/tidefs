// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![no_std]
#![forbid(unsafe_code)]
//! Checked guest-queue rules. These do not validate or map guest addresses.
mod ticket;

mod lifetime {
    include!("registers.rs");
    include!("owner.rs");
}
pub use lifetime::{with_queue, Queue, Ticket};
