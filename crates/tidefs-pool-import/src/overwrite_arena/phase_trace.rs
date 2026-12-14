// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded diagnostics for the private arena QA process, not telemetry.
use std::{fs::{File, OpenOptions}, os::unix::fs::OpenOptionsExt, path::Path, sync::{OnceLock, atomic::{AtomicUsize, Ordering}}};

static OUTPUT: OnceLock<Option<File>> = OnceLock::new();
static COUNT: AtomicUsize = AtomicUsize::new(0);
const LIMIT: usize = 16_384;

pub(super) fn stamp() -> Option<u64> {
    OUTPUT.get_or_init(|| {
        let path = std::env::var_os("TIDEFS_ARENA_QA_HOST_TRACE")?;
        let path = Path::new(&path);
        if path.parent()? != Path::new("/run") || !path.file_name()?.to_str()?.starts_with("arena-host-phase-") {
            return None;
        }
        let file = OpenOptions::new().append(true).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as _).open(path).ok()?;
        file.metadata().ok()?.is_file().then_some(file)
    }).as_ref()?;
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Some(t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64)
}

pub(super) fn mark(t: Option<u64>, phase: u8, pool: [u8; 16], birth: (u64, u64)) {
    let Some(t) = t else { return; };
    if COUNT.fetch_add(1, Ordering::Relaxed) >= LIMIT { return; }
    let file = OUTPUT.get().and_then(Option::as_ref).expect("clock implies open phase trace");
    let mut record = [0; 48];
    record[0] = phase;
    record[8..16].copy_from_slice(&t.to_le_bytes());
    record[16..32].copy_from_slice(&pool);
    record[32..40].copy_from_slice(&birth.0.to_le_bytes());
    record[40..48].copy_from_slice(&birth.1.to_le_bytes());
    // One append syscall prevents the two processes interleaving records.
    // A missing or truncated record invalidates the run in the parser.
    let _ = rustix::io::write(file, &record);
}
