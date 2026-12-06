// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match linux::run() {
        Ok(b) => {
            println!("TIDEFS-BASES {} {}", b.hiprio, b.requests);
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("tidefs-virtiofs-worker: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("tidefs-virtiofs-worker requires Linux");
    std::process::ExitCode::FAILURE
}
