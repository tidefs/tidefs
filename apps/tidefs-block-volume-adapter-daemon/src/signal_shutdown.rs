// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![allow(unsafe_code)]

use std::os::unix::thread::JoinHandleExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

#[path = "serve_signal.rs"]
mod rule;

/// Safe wrapper around the POSIX sigwait shutdown pattern used by live ublk
/// entrypoints. Drop wakes and joins the waiter; the serving command keeps
/// its signal mask through process exit.
pub struct SignalShutdownThread {
    handle: Option<JoinHandle<()>>,
    finishing: Arc<AtomicBool>,
}

impl SignalShutdownThread {
    pub fn finish(self) {
        drop(self);
    }
}

impl Drop for SignalShutdownThread {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        self.finishing.store(true, Ordering::Release);
        // SAFETY: this live join handle owns the waiter's pthread identity.
        // A process- or caller-directed wake is not a substitute for this.
        let _ = unsafe { libc::pthread_kill(handle.as_pthread_t(), libc::SIGUSR1) };
        let _ = handle.join();
    }
}

/// Block SIGTERM/SIGINT in the caller and spawn a sigwait thread that flips
/// `shutdown` when either signal arrives. SIGUSR1 is reserved for
/// [`SignalShutdownThread::finish`].
///
/// # Errors
///
/// Returns an error string if `pthread_sigmask` rejects the signal mask.
pub fn install_signal_shutdown_thread(
    log_prefix: &'static str,
    shutdown: Arc<AtomicBool>,
) -> Result<SignalShutdownThread, String> {
    install(log_prefix, shutdown, false)
}

/// Handle HUP as a refusal only for the regular/device backing CLI. The
/// other live commands keep their existing HUP disposition.
///
/// # Errors
/// Returns an error if shutdown signals cannot be blocked or the waiter cannot start.
pub fn install_serve_signals(shutdown: Arc<AtomicBool>) -> Result<SignalShutdownThread, String> {
    install("tidefs ublk-serve", shutdown, true)
}

fn install(
    log_prefix: &'static str,
    shutdown: Arc<AtomicBool>,
    refuse_hangup: bool,
) -> Result<SignalShutdownThread, String> {
    // SAFETY: both sets are plain C objects; sigemptyset initializes the
    // mask and pthread_sigmask writes the caller's prior mask into previous.
    let (mask, previous) = unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        let mut previous: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGUSR1] {
            libc::sigaddset(&mut mask, sig);
        }
        if refuse_hangup {
            libc::sigaddset(&mut mask, libc::SIGHUP);
        }
        let rc = libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut previous);
        if rc != 0 {
            return Err(format!("failed to block shutdown signals: {rc}"));
        }
        (mask, previous)
    };
    let finishing = Arc::new(AtomicBool::new(false));
    let owner = Arc::clone(&finishing);
    let handle = std::thread::Builder::new()
        .name("ublk-sigwait".into())
        .spawn(move || loop {
            let mut sig = 0;
            // SAFETY: mask stays initialized in this thread. sigwait writes one c_int.
            let rc = unsafe { libc::sigwait(&mask, &mut sig) };
            if rc != 0 {
                shutdown.store(true, Ordering::Release);
                tidefs_diagnostic_output::message(format_args!(
                    "{log_prefix}: sigwait failed: {rc}; stopping"
                ));
                break;
            }
            match rule::choose(sig, owner.load(Ordering::Acquire)) {
                rule::Action::RefuseResize => tidefs_diagnostic_output::message(format_args!(
                    "{log_prefix}: SIGHUP: live resize not supported; keeping the current disk"
                )),
                rule::Action::RequestShutdown => {
                    shutdown.store(true, Ordering::Release);
                    tidefs_diagnostic_output::message(format_args!(
                        "{log_prefix}: received signal {sig}, initiating graceful shutdown"
                    ));
                }
                rule::Action::FinishWaiter => break,
                rule::Action::Ignore => (),
            }
        })
        .map_err(|error| {
            // SAFETY: spawn failed on the installing thread; restore its saved mask.
            unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
            }
            format!("start signal waiter: {error}")
        })?;
    Ok(SignalShutdownThread {
        handle: Some(handle),
        finishing,
    })
}
