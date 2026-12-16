// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Experimental synchronous checkpoint timing, scoped to one FUSE callback.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

type Sample = (&'static str, u128);
thread_local! {
    static SAMPLES: RefCell<Option<Vec<Sample>>> = const { RefCell::new(None) };
}

/// Start a trace on the receiver thread. Only checkpoints using the overlay
/// emit a row. Do not retain traces or emit inside the timed phases.
pub struct Request {
    start: Instant,
    inode: u64,
}

impl Request {
    pub fn begin(inode: u64) -> Option<Self> {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var_os("TIDEFS_QA_OVERLAY_PHASES").is_some()) {
            return None;
        }
        SAMPLES.with(|samples| {
            *samples.borrow_mut() = Some(Vec::with_capacity(24));
        });
        Some(Self { start: Instant::now(), inode })
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed().as_nanos();
        let samples = SAMPLES.with(|samples| samples.borrow_mut().take()).unwrap_or_default();
        if !samples.iter().any(|(name, _)| *name == "reclaim_check") {
            return;
        }
        use std::fmt::Write as _;
        let mut line = format!("QA overlay-phase inode={} callback={elapsed}", self.inode);
        for (name, time) in samples {
            let _ = write!(line, " {name}={time}");
        }
        eprintln!("{line}");
    }
}

/// Elapsed wall time at a scope boundary. Nested timings are inclusive.
pub struct Phase {
    name: &'static str,
    start: Option<Instant>,
}

impl Phase {
    pub fn start(name: &'static str) -> Self {
        let start = SAMPLES.with(|samples| samples.borrow().is_some()).then(Instant::now);
        Self { name, start }
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let elapsed = start.elapsed().as_nanos();
            SAMPLES.with(|samples| {
                if let Some(samples) = samples.borrow_mut().as_mut() {
                    samples.push((self.name, elapsed));
                }
            });
        }
    }
}

/// Private mounted control: hold after both normal writes and before the
/// shared barrier. Arm only inside the timed FUSE callback.
pub(crate) fn before_normal_selector_sync() -> std::io::Result<()> {
    if !SAMPLES.with(|samples| samples.borrow().is_some()) {
        return Ok(());
    }
    let Some(area) = std::env::var_os("TIDEFS_QA_OVERLAY_HOLD") else { return Ok(()); };
    let area = std::path::Path::new(&area);
    if !area.join("arm").is_file() {
        return Ok(());
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(area.join("reached"))?;
    let start = Instant::now();
    while !area.join("release").is_file() {
        if start.elapsed() >= std::time::Duration::from_secs(15) {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(())
}
