// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable WRITE broker observations, never a receipt or authorization.
use super::Work;
use rustix::{
    process::Pid,
    time::{clock_gettime, ClockId},
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    time::Duration,
};

pub(in crate::overwrite_arena) fn now_if(enabled: bool) -> u64 {
    if !enabled {
        return 0;
    }
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

pub(super) struct Row {
    work: Work,
    peer: Pid,
    receive: u64,
    admitted: u64,
    custody: Option<[u64; 5]>,
}

impl Row {
    pub(super) fn new(
        peer: Pid,
        work: Work,
        receive: u64,
        admitted: u64,
        custody: Option<[u64; 5]>,
    ) -> Self {
        Self {
            work,
            peer,
            receive,
            admitted,
            custody,
        }
    }
}

pub(super) struct Trace {
    file: File,
    admission: bool,
    hold_unread: Option<PathBuf>,
}

impl Trace {
    pub(super) fn open() -> io::Result<Option<Self>> {
        std::env::var_os("TIDEFS_COMPACT_QA_WRITE_TRACE")
            .map(|path| {
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(path)
                    .map(|file| Self {
                        file,
                        admission: std::env::var_os("TIDEFS_COMPACT_QA_ADMISSION_TRACE").is_some(),
                        hold_unread: std::env::var_os("TIDEFS_COMPACT_QA_HOLD_UNREAD").map(PathBuf::from),
                    })
            })
            .transpose()
    }

    pub(super) fn hold_before_receive(&self, pid: Pid) -> io::Result<()> {
        let Some(marker) = &self.hold_unread else {
            return Ok(());
        };
        // Registration and other startup traffic must run before the cut.
        if !marker.with_extension("arm").try_exists()? {
            return Ok(());
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(marker)?;
        writeln!(file, "{}", pid.as_raw_pid())?;
        drop(file);
        // Leave the offer on its actual socket, not in a decoded resource.
        // The fixture kills this process while it holds the unread queue.
        std::thread::sleep(Duration::from_secs(20));
        Err(io::Error::other("unread compact offer was not cut"))
    }

    pub(super) fn admission_marks(&self) -> Option<[u64; 5]> {
        self.admission.then_some([0; 5])
    }

    pub(super) fn record(&mut self, row: Row, worker: [u64; 2], response: u64, status: u8) {
        let t = row.work.first;
        let fields = [
            row.peer.as_raw_pid() as u64,
            t.serial,
            t.birth.0,
            t.birth.1,
            t.grain,
            row.work.grains() as u64,
            row.receive,
            row.admitted,
            worker[0],
            worker[1],
            response,
            status.into(),
        ];
        let mut bytes = [0; 168];
        bytes[..16].copy_from_slice(&t.identity.pool);
        bytes[16..32].copy_from_slice(&t.identity.member);
        for (out, value) in bytes[32..].chunks_exact_mut(8).zip(fields) {
            out.copy_from_slice(&value.to_le_bytes());
        }
        for (out, value) in bytes[128..]
            .chunks_exact_mut(8)
            .zip(row.custody.unwrap_or_default())
        {
            out.copy_from_slice(&value.to_le_bytes());
        }
        // Record after the response. A killed service may leave a missing
        // row; the harness must reject an incomplete join, never infer it.
        if let Err(error) = self.file.write_all(&bytes) {
            eprintln!("compact WRITE broker trace: {error}");
        }
    }
}
