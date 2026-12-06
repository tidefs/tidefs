// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable child-process tests of the real backing ring's retirement paths.
#![cfg(all(target_os = "linux", feature = "ublk-host"))]
use std::{
    io::Write,
    os::{
        fd::AsFd,
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    process::Command,
    time::{Duration, Instant},
};
use tidefs_block_volume_adapter_daemon::ublk_io_uring::UblkIoUringDispatcher as Ring;

// Refuse io_uring_enter either always, or only when waiting for a previously
// submitted operation (to_submit == 0). Other syscalls remain untouched.
fn deny_enter(wait_only: bool) {
    let insn = |code: u32, jf, k| libc::sock_filter {
        code: code as u16,
        jt: 0,
        jf,
        k,
    };
    let mut filter = vec![
        insn(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0),
        insn(
            libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
            if wait_only { 3 } else { 1 },
            libc::SYS_io_uring_enter as u32,
        ),
    ];
    if wait_only {
        // seccomp_data.args[1] is a native u64. Read its low word.
        filter.push(insn(
            libc::BPF_LD | libc::BPF_W | libc::BPF_ABS,
            0,
            if cfg!(target_endian = "little") {
                24
            } else {
                28
            },
        ));
        filter.push(insn(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, 1, 0));
    }
    filter.push(insn(
        libc::BPF_RET | libc::BPF_K,
        0,
        libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
    ));
    filter.push(insn(
        libc::BPF_RET | libc::BPF_K,
        0,
        libc::SECCOMP_RET_ALLOW,
    ));
    let prog = libc::sock_fprog {
        len: filter.len() as _,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: child thread only; Linux copies the live filter before return.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        assert_eq!(
            libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog),
            0
        );
    }
}

extern "C" fn wake(_: libc::c_int) {}
fn interrupted_read(fatal: bool) {
    let (reader, mut writer) = UnixStream::pair().unwrap();
    let mut ring = Ring::new(reader.as_fd()).unwrap();
    // SAFETY: a no-op handler without SA_RESTART in this disposable process.
    let tid = unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = wake as *const () as usize;
        libc::sigemptyset(&mut act.sa_mask);
        assert_eq!(
            libc::sigaction(libc::SIGUSR1, &act, std::ptr::null_mut()),
            0
        );
        libc::syscall(libc::SYS_gettid)
    };
    if fatal {
        deny_enter(true);
    }
    let peer = std::thread::spawn(move || {
        let path = format!("/proc/self/task/{tid}/syscall");
        let wait_for = |want: u64| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let line = std::fs::read_to_string(&path).unwrap();
                let mut args = line.split_whitespace();
                if args.next().and_then(|n| n.parse::<libc::c_long>().ok())
                    == Some(libc::SYS_io_uring_enter)
                    && args
                        .nth(1)
                        .and_then(|n| u64::from_str_radix(n.trim_start_matches("0x"), 16).ok())
                        == Some(want)
                {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "did not observe io_uring_enter with to_submit={want}: {line}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        wait_for(1);
        // SAFETY: signal only the live reader thread in this process.
        assert_eq!(
            unsafe { libc::syscall(libc::SYS_tgkill, libc::getpid(), tid, libc::SIGUSR1) },
            0
        );
        if !fatal {
            wait_for(0);
        } else {
            std::thread::sleep(Duration::from_secs(1));
        }
        writer.write_all(b"r").unwrap();
    });
    let mut dst = [0; 1];
    let result = ring.read_at(0, &mut dst);
    peer.join().unwrap();
    assert!(!fatal, "ambiguous retirement returned {result:?}");
    assert_eq!(result.unwrap(), 1);
    assert_eq!(dst, *b"r");
    assert_eq!((ring.inflight_count(), ring.read_ops), (0, 1));
}

#[test]
#[ignore = "requires disposable Linux guest with seccomp, io_uring and procfs"]
fn real_wait_retirement() {
    const KEY: &str = "TIDEFS_TEST_BACKING_RETIREMENT";
    if let Ok(case) = std::env::var(KEY) {
        match case.as_str() {
            "unsubmitted" => {
                let file = tempfile::tempfile().unwrap();
                let mut ring = Ring::new(file.as_fd()).unwrap();
                deny_enter(false);
                assert_eq!(ring.flush().unwrap_err().linux_errno(), -libc::EPERM);
                assert_eq!(
                    ring.inflight_count(),
                    0,
                    "unsubmitted tag survived refused enter"
                );
                assert!(!ring.queue_processed());
                assert_eq!(ring.submit_flush().unwrap_err().linux_errno(), -libc::EIO);
            }
            "interrupt" => interrupted_read(false),
            "ambiguous" => interrupted_read(true),
            _ => unreachable!(),
        };
        return;
    }
    for case in ["unsubmitted", "interrupt", "ambiguous"] {
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "real_wait_retirement",
                "--ignored",
                "--nocapture",
            ])
            .env(KEY, case)
            .output()
            .unwrap();
        if case == "ambiguous" {
            assert_eq!(child.status.signal(), Some(libc::SIGABRT), "{child:?}");
            assert!(
                String::from_utf8_lossy(&child.stderr)
                    .contains("aborting to protect the outstanding borrow"),
                "unexpected cause of SIGABRT: {child:?}"
            );
        } else {
            assert!(child.status.success(), "{case}: {child:?}");
        }
    }
}
