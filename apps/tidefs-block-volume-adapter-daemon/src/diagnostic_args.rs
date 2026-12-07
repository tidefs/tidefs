// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{host_queue_default, parse_queue_count, AppError};
use std::ffi::OsString;
mod scan;
pub(crate) use scan::parse;

const RING: &str = "--io-uring";
const POLLS: &str = "--max-polls";
const QUEUES: &str = "--nr-hw-queues";
// fio and mount smoke tests rely on the long no-argument window.
const DEFAULT_POLLS: u32 = 99_999;
pub(crate) struct DiagnosticArgs {
    pub direct: bool,
    pub polls: u32,
    pub queues: u16,
}
fn word(words: &mut impl Iterator<Item = OsString>) -> Result<Option<String>, AppError> {
    words
        .next()
        .map(|s| {
            s.into_string()
                .map_err(|_| AppError::new("queue diagnostic arguments must be UTF-8"))
        })
        .transpose()
}
fn operand(words: &mut impl Iterator<Item = OsString>, flag: &str) -> Result<String, AppError> {
    word(words)?.ok_or_else(|| AppError::new(format!("{flag} requires a value")))
}
fn poll_count(value: String) -> Result<u32, AppError> {
    value
        .parse()
        .map_err(|_| AppError::new("--max-polls requires an unsigned 32-bit count"))
}
fn unknown(flag: &str) -> AppError {
    AppError::new(format!("unknown queue diagnostic argument `{flag}`"))
}
fn duplicate(flag: &str) -> AppError {
    AppError::new(format!("duplicate {flag}"))
}
