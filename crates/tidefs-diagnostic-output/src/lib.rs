// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::io::Write;

/// Write one diagnostic to stderr. On Linux, copying into a pipe never
/// waits for a reader, and a line that cannot fit may be dropped. Changing
/// the inherited flags affects other processes; polling before a write
/// would race another writer. Other destinations retain ordinary writes.
pub fn message(message: std::fmt::Arguments<'_>) {
    let stderr = std::io::stderr();
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{FileType, fstat};
        use rustix::pipe::{PIPE_BUF, PipeFlags, SpliceFlags, pipe_with, tee};

        let Ok(stat) = fstat(&stderr) else { return };
        if FileType::from_raw_mode(stat.st_mode) == FileType::Fifo {
            let mut bytes = [0; PIPE_BUF];
            let mut line = std::io::Cursor::new(&mut bytes[..]);
            if writeln!(line, "{message}").is_err() {
                return;
            }
            let len = line.position() as usize;
            let Ok((read, write)) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) else {
                return;
            };
            if rustix::io::write(&write, &bytes[..len]) == Ok(len) {
                let _ = tee(&read, &stderr, len, SpliceFlags::NONBLOCK);
            }
            return;
        }
    }
    let _ = writeln!(stderr.lock(), "{message}");
}
