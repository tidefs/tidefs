// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;

use rustix::process::{Pid, test_kill_process};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Scope {
    boot: String,
    pid_namespace: u64,
    time_namespace: u64,
}

impl Scope {
    pub(super) fn current() -> io::Result<Self> {
        let status = fs::read_to_string("/proc/self/status")?;
        let caller = std::process::id();
        let mut pids = status
            .lines()
            .find_map(|line| line.strip_prefix("NStgid:"))
            .ok_or_else(|| invalid("procfs has no PID namespace information"))?
            .split_ascii_whitespace();
        if pids.next().and_then(|pid| pid.parse().ok()) != Some(caller) || pids.next().is_some() {
            return Err(invalid("procfs does not show the current PID namespace"));
        }
        Ok(Self {
            boot: fs::read_to_string("/proc/sys/kernel/random/boot_id")?
                .trim()
                .to_owned(),
            pid_namespace: fs::metadata("/proc/self/ns/pid")?.ino(),
            time_namespace: fs::metadata("/proc/self/ns/time")?.ino(),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ImportProcess {
    pid: Pid,
    start: u64,
    scope: Scope,
}

impl ImportProcess {
    pub(super) fn current() -> io::Result<Self> {
        let scope = Scope::current()?;
        let pid = Pid::from_raw(std::process::id() as i32)
            .filter(|pid| pid.as_raw_nonzero().get() >= 2)
            .ok_or_else(|| invalid("Pool owner PID must be at least 2"))?;
        let start = proc_start(&fs::read("/proc/self/stat")?, pid)?;
        Ok(Self { pid, start, scope })
    }

    pub(super) fn decode(record: &str) -> io::Result<Self> {
        let fields = record.split_ascii_whitespace().collect::<Vec<_>>();
        let [pid, start, boot, pid_namespace, time_namespace] = fields.as_slice() else {
            return Err(invalid(
                "expected PID, process start, boot ID and namespace IDs",
            ));
        };
        let pid = pid
            .parse::<i32>()
            .ok()
            .filter(|&pid| pid >= 2)
            .and_then(Pid::from_raw)
            .ok_or_else(|| invalid("invalid import owner PID"))?;
        let start = start
            .parse()
            .map_err(|_| invalid("invalid import owner start"))?;
        let pid_namespace = pid_namespace
            .parse()
            .map_err(|_| invalid("invalid import PID namespace"))?;
        let time_namespace = time_namespace
            .parse()
            .map_err(|_| invalid("invalid import time namespace"))?;
        Ok(Self {
            pid,
            start,
            scope: Scope {
                boot: (*boot).to_owned(),
                pid_namespace,
                time_namespace,
            },
        })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn authenticates(&self, pid: Pid, scope_read: impl FnOnce()) -> io::Result<bool> {
        if self.pid != pid {
            return Ok(false);
        }
        let current = Scope::current()?;
        scope_read();
        Ok(!self.is_stale(&current)?)
    }

    pub(super) fn is_stale(&self, current: &Scope) -> io::Result<bool> {
        if self.scope != *current {
            return Err(invalid(
                "import owner belongs to a different boot, PID or time namespace",
            ));
        }
        let path = format!("/proc/{}/stat", self.pid.as_raw_nonzero());
        match fs::read(&path) {
            Ok(stat) => Ok(proc_start(&stat, self.pid)? != self.start),
            // A filtered procfs can hide a process that is still alive.
            // Only ESRCH in the checked PID namespace proves absence.
            Err(error) if error.kind() == ErrorKind::NotFound => {
                match test_kill_process(self.pid) {
                    Err(rustix::io::Errno::SRCH) => Ok(true),
                    Ok(()) | Err(rustix::io::Errno::PERM) => Ok(false),
                    Err(error) => Err(error.into()),
                }
            }
            Err(error) => Err(error),
        }
    }
}

impl std::fmt::Display for ImportProcess {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "{} {} {} {} {}",
            self.pid.as_raw_nonzero(),
            self.start,
            self.scope.boot,
            self.scope.pid_namespace,
            self.scope.time_namespace
        )
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn proc_start(stat: &[u8], pid: Pid) -> io::Result<u64> {
    // comm can contain whitespace, ')', and bytes outside UTF-8. Only
    // parse the ASCII fields before its opening and after its final ')'.
    let bad = || invalid("invalid process stat for import owner");
    let open = stat.iter().position(|&b| b == b'(').ok_or_else(bad)?;
    let close = stat
        .iter()
        .rposition(|&b| b == b')')
        .filter(|&i| i > open)
        .ok_or_else(bad)?;
    if std::str::from_utf8(&stat[..open])
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        != Some(pid.as_raw_nonzero().get())
    {
        return Err(bad());
    }
    // Field 3 (state) follows comm; starttime is field 22.
    std::str::from_utf8(&stat[close + 1..])
        .ok()
        .and_then(|s| s.split_ascii_whitespace().nth(19))
        .and_then(|s| s.parse().ok())
        .ok_or_else(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_start_ignores_non_utf8_and_parens_in_comm() {
        let stat = b"19 (n)evil (\xff\n) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 42 100";
        assert_eq!(proc_start(stat, Pid::from_raw(19).unwrap()).unwrap(), 42);
        assert!(proc_start(stat, Pid::from_raw(18).unwrap()).is_err());
        assert!(proc_start(b"19 (short) R 1", Pid::from_raw(19).unwrap()).is_err());
    }
}
