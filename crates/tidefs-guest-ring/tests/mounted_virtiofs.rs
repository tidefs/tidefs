// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]

const EXPECTED: [&str; 15] = include!("support/probe-trace.inc");
// Read at most one byte past the fixture's end: an oversized member cannot
// exhaust memory or be mistaken for an exact match of its original prefix.
fn capture(reader: impl std::io::Read, size: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let limit = u64::try_from(size)
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| std::io::Error::other("invalid fixture size"))?;
    let mut bytes = Vec::new();
    reader.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}
fn same_member(size: usize, before: &[u8], after: &[u8]) -> bool {
    include!("support/probe-member.inc")
}
fn verdict(prior: bool, unchanged: bool) -> bool {
    include!("support/probe-verdict.inc")
}

#[test]
fn full_member_check_rejects_a_changed_byte_or_length() {
    let before = b"abcd";
    for (after, matches) in [
        (&b"abcd"[..], true),
        (b"Abcd", false),
        (b"abCd", false),
        (b"abcD", false),
        (b"abc", false),
        (b"abcde12345", false),
    ] {
        let observed = capture(after, before.len()).unwrap();
        assert_eq!(observed.len(), after.len().min(before.len() + 1));
        let unchanged = same_member(before.len(), before, &observed);
        assert_eq!(verdict(true, unchanged), matches);
        assert!(!verdict(false, unchanged));
    }
    assert!(!same_member(5, before, before));
    assert!(!same_member(3, before, before));
}
fn space_matches(serial: &str, free: &[u64]) -> bool {
    serial
        .lines()
        .filter_map(|line| line.strip_prefix("TIDEFS-SPACE:"))
        .eq(free.iter().map(|n| format!("free={n}")))
}

#[test]
fn free_counts_must_match_in_order() {
    let report = "TIDEFS-SPACE:free=42\r\n";
    assert!(space_matches(report, &[42]));
    assert!(!space_matches(report, &[41]));
    assert!(!space_matches("", &[42]));
    assert!(!space_matches(&report.repeat(2), &[42]));
    let successive = format!("{report}TIDEFS-SPACE:free=39\r\n");
    assert!(space_matches(&successive, &[42, 39]));
    assert!(!space_matches(&successive, &[39, 42]));
}
fn accepted(serial: &str, backend: bool, qemu: bool, quiet: bool) -> bool {
    let marks = serial
        .lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("TIDEFS-MOUNT:"));
    include!("support/probe-accept.inc")
}

#[test]
fn a_zero_exit_cannot_hide_a_missing_or_failed_observation() {
    let serial = EXPECTED.map(|s| format!("TIDEFS-MOUNT:{s}\r\n")).concat();
    assert!(accepted(&serial, true, true, true));
    for mark in EXPECTED {
        let line = format!("TIDEFS-MOUNT:{mark}\r\n");
        assert!(!accepted(&serial.replace(&line, ""), true, true, true));
    }
    assert!(!accepted(
        &(serial.clone() + "TIDEFS-MOUNT:failed-1\n"),
        true,
        true,
        true
    ));
    assert!(!accepted(&serial, false, true, true));
    assert!(!accepted(&serial, true, false, true));
    assert!(!accepted(&serial, true, true, false));
}

#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
#[path = "support/fuse_handoff.rs"]
mod fuse_handoff;

#[cfg(all(target_os = "linux", feature = "canonical-lookup"))]
mod linux {
    use super::*;
    use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
    use rustix::net::{
        sendmsg, socketpair, AddressFamily, SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
        SocketFlags, SocketType,
    };
    use std::{
        env,
        fs::File,
        io::{self, IoSlice, Read, Write},
        mem::MaybeUninit,
        os::{
            fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
            unix::net::{UnixListener, UnixStream},
        },
        path::{Path, PathBuf},
        process::{Child, Command, ExitStatus, Stdio},
        thread,
        time::{Duration, Instant},
    };
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

    fn asset(key: &str) -> PathBuf {
        let p = PathBuf::from(env::var_os(key).unwrap_or_else(|| {
            panic!("set {key} as described in validation/guest-virtiofs/README.md")
        }));
        assert!(p.is_file(), "{key} is not a regular file: {p:?}");
        p
    }
    fn log(path: &Path) -> io::Result<String> {
        let f = File::open(path)?;
        let mut buf = Vec::new();
        f.take(1024 * 1024 + 1).read_to_end(&mut buf)?;
        if buf.len() > 1024 * 1024 {
            return Err(io::Error::other("probe log exceeds 1 MiB"));
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
    #[derive(Debug, Copy, Clone)]
    enum LockStage {
        Mounted,
        AfterShutdown,
    }
    fn check_import(member: &Path, id: MemberIdentity, stage: LockStage) -> io::Result<()> {
        let owned = LocalPool::import(member, id, 0);
        let result = &owned;
        if include!("support/probe-lock.inc") {
            return Ok(());
        }
        Err(io::Error::other(match result {
            Ok(_) => format!("writer import unexpectedly succeeded at {stage:?}"),
            Err(e) => format!("writer import at {stage:?}: {e:?}"),
        }))
    }

    struct Managed(Child);
    impl Drop for Managed {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    impl Managed {
        fn wait_until(&mut self, end: Instant) -> io::Result<ExitStatus> {
            loop {
                if let Some(status) = self.0.try_wait()? {
                    return Ok(status);
                }
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "child deadline"));
                }
                thread::sleep(left.min(Duration::from_millis(20)));
            }
        }
    }
    fn worker_input(tag: &[u8], rights: &[BorrowedFd<'_>]) -> io::Result<OwnedFd> {
        let (tx, rx) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        let mut buf = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
        let mut aux = SendAncillaryBuffer::new(&mut buf);
        if !rights.is_empty() && !aux.push(SendAncillaryMessage::ScmRights(rights)) {
            return Err(io::Error::other("cannot send worker rights"));
        }
        if sendmsg(&tx, &[IoSlice::new(tag)], &mut aux, SendFlags::empty())? != tag.len() {
            return Err(io::Error::other("short worker handoff"));
        }
        Ok(rx)
    }
    fn worker_command(
        input: OwnedFd,
        path: &Path,
        pid: u32,
        len: u64,
        lookup_rows: u16,
    ) -> Command {
        // The override is only for a test binary copied into another Linux VM.
        let mut cmd = Command::new(
            env::var_os("TIDEFS_PROBE_WORKER")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_tidefs-virtiofs-worker").into()),
        );
        cmd.stdin(Stdio::from(input))
            .arg(path)
            .args(["11".repeat(16), "12".repeat(16), "13".repeat(16)])
            .args([
                "0",
                &pid.to_string(),
                "0",
                "0",
                "1073741824",
                &len.to_string(),
                "0",
                &lookup_rows.to_string(),
            ]);
        cmd
    }
    fn read_bases(line: &str) -> io::Result<(u16, u16)> {
        let mut fields = line.split_whitespace();
        let number = |s: Option<&str>| s.and_then(|x| x.parse::<u16>().ok());
        match (
            fields.next(),
            number(fields.next()),
            number(fields.next()),
            fields.next(),
        ) {
            (Some("TIDEFS-BASES"), Some(h), Some(r), None) => Ok((h, r)),
            _ => Err(io::Error::other("invalid worker base report")),
        }
    }
    #[test]
    fn worker_rejects_bad_handoffs_before_touching_the_peer() {
        use std::{io::Write, net::Shutdown};
        let ram: File = memfd_create(
            "test-worker",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .unwrap()
        .into();
        ram.set_len(4096).unwrap();
        fcntl_add_seals(&ram, SealFlags::GROW | SealFlags::SHRINK).unwrap();
        let unsealed: File = memfd_create(
            "test-worker-no-seals",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .unwrap()
        .into();
        unsealed.set_len(4096).unwrap();
        let pid = std::process::id();
        #[derive(Copy, Clone, Debug, PartialEq, Eq)]
        enum Bad {
            Channel,
            Tag,
            TooLong,
            FewRights,
            ExtraRights,
            WrongPid,
            Unsealed,
            OutsideRam,
            Nonblocking,
        }
        use Bad::*;
        for case in [
            Channel,
            Tag,
            TooLong,
            FewRights,
            ExtraRights,
            WrongPid,
            Unsealed,
            OutsideRam,
            Nonblocking,
        ] {
            let (peer, mut frontend) = UnixStream::pair().unwrap();
            let mut observer = peer.try_clone().unwrap();
            frontend.write_all(b"untouched").unwrap();
            frontend.shutdown(Shutdown::Write).unwrap();
            if case == Nonblocking {
                peer.set_nonblocking(true).unwrap();
            }
            let rights = match case {
                FewRights => vec![peer.as_fd()],
                ExtraRights => vec![peer.as_fd(), ram.as_fd(), ram.as_fd()],
                Unsealed => vec![peer.as_fd(), unsealed.as_fd()],
                _ => vec![peer.as_fd(), ram.as_fd()],
            };
            let tag = match case {
                Tag => &b"BAD!"[..],
                TooLong => &b"TFS1extra"[..],
                _ => &b"TFS1"[..],
            };
            let input = if case == Channel {
                UnixStream::pair().unwrap().0.into()
            } else {
                worker_input(tag, &rights).unwrap()
            };
            let out = worker_command(
                input,
                Path::new("/unused-by-worker"),
                if case == WrongPid { pid + 1 } else { pid },
                if case == OutsideRam { 8192 } else { 4096 },
                8,
            )
            .output()
            .unwrap();
            assert!(!out.status.success());
            assert!(out.stdout.is_empty());
            assert!(!out.stderr.is_empty(), "missing diagnostic for {case:?}");
            let mut left = Vec::new();
            observer.read_to_end(&mut left).unwrap();
            assert_eq!(left, b"untouched");
        }
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn mount_read_unmount() {
        mount_probe(Probe::ReadOnly, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn mount_unlink_sync_recover() {
        mount_probe(Probe::Unlink, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn synced_guest_replace_survives_worker_loss() {
        mount_probe(Probe::RenameCut, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn synced_guest_file_write_survives_worker_loss() {
        mount_probe(Probe::WriteCut, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn synced_guest_regrowth_survives_worker_loss() {
        mount_probe(Probe::ResizeCut, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn synced_guest_hard_link_survives_worker_loss() {
        mount_probe(Probe::LinkCut, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn synced_staging_file_does_not_replace_destination() {
        mount_probe(Probe::StageCut, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn synced_install_preserves_old_open_reader() {
        mount_probe(Probe::InstallCut, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn exclusive_guest_create_survives_worker_loss() {
        mount_probe(Probe::CreateCut, false);
    }
    #[test]
    #[ignore = "requires QEMU guest assets, tidefsctl, /dev/fuse, and fusermount"]
    fn guest_to_host_fuse_exact_root_handoff() {
        mount_probe(Probe::HostHandoff, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_guest_resize() {
        mount_probe(Probe::ResizeCut, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_serving_guest_files() {
        mount_probe(Probe::ReadOnly, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_guest_unlink() {
        mount_probe(Probe::Unlink, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_guest_file_write() {
        mount_probe(Probe::WriteCut, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_guest_rename() {
        mount_probe(Probe::RenameCut, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_guest_link() {
        mount_probe(Probe::LinkCut, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_guest_create_and_write() {
        mount_probe(Probe::CreateCut, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refuse_retained_root_before_guest_save_and_install() {
        mount_probe(Probe::InstallCut, true);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn detached_inode_survives_guest_pin_table_pressure() {
        mount_probe(Probe::Pressure, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn full_lookup_table_refuses_create_before_publishing_the_name() {
        mount_probe(Probe::Room, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn hard_links_share_a_lookup_row_but_need_directory_space() {
        mount_probe(Probe::AliasRoom, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn alias_write_reaches_the_old_descriptor_but_not_an_equal_content_neighbor() {
        mount_probe(Probe::AliasWrite, false);
    }
    #[test]
    #[ignore = "requires QEMU and a trusted ARM64 kernel and probe initramfs"]
    fn refused_overwrite_leaves_four_frames_for_a_hard_link() {
        mount_probe(Probe::Headroom, false);
    }
    #[derive(PartialEq, Eq, Clone, Copy)]
    enum Probe {
        ReadOnly,
        Unlink,
        RenameCut,
        WriteCut,
        ResizeCut,
        LinkCut,
        StageCut,
        InstallCut,
        CreateCut,
        HostHandoff,
        Pressure,
        Room,
        AliasRoom,
        AliasWrite,
        Headroom,
    }
    fn mount_probe(probe: Probe, stale: bool) {
        let edit = probe != Probe::ReadOnly;
        let write = probe == Probe::WriteCut;
        let resize = probe == Probe::ResizeCut;
        let (mode, completed) = match probe {
            Probe::ReadOnly => ("ro", None),
            Probe::Unlink => ("unlink", None),
            Probe::RenameCut => ("rename", Some("replace-synced")),
            Probe::WriteCut => ("write", Some("write-synced")),
            Probe::ResizeCut => ("resize", Some("resize-synced")),
            Probe::LinkCut => ("link", Some("link-synced")),
            Probe::AliasRoom => ("aliasroom", Some("aliasroom-synced")),
            Probe::AliasWrite => ("aliaswrite", Some("aliaswrite-synced")),
            Probe::Headroom => ("headroom", Some("headroom-synced")),
            Probe::HostHandoff => ("handoff", None),
            Probe::CreateCut => ("create", Some("create-synced")),
            Probe::Pressure => ("pressure", Some("pressure-synced")),
            Probe::Room => ("room", Some("room-synced")),
            Probe::StageCut => ("stage", Some("stage-synced")),
            Probe::InstallCut => ("install", Some("install-synced")),
        };
        let save = matches!(probe, Probe::StageCut | Probe::InstallCut);
        let cut = completed.is_some();
        let fixture_bytes = 2 * LABEL_AREA_BYTES
            + if probe == Probe::Pressure {
                16 * 1024 * 1024 // append space for over 260 namespace publications
            } else if probe == Probe::Headroom {
                29 * 4096
            } else {
                1024 * 1024
            };
        let kernel = asset("TIDEFS_PROBE_KERNEL");
        let initrd = asset("TIDEFS_PROBE_INITRD");
        let t = tempfile::tempdir().unwrap();
        let member = t.path().join("member");
        let id = MemberIdentity {
            pool: [17; 16],
            member: [18; 16],
        };
        let dataset = DatasetId([19; 16]);
        let previous = {
            let mut p = LocalPool::create_new(&member, id, fixture_bytes).unwrap();
            p.create_filesystem(dataset).unwrap();
            let prior = p.create_file(dataset, b"other", b"second").unwrap();
            if probe == Probe::AliasWrite {
                p.create_file(dataset, b"twin", b"second").unwrap();
            }
            // 63 distinct 64-byte records, including embedded NULs.
            let records: String = (0..63).map(|i| format!("{i:04}\0{:059}", i + 1)).collect();
            assert_eq!(records.len(), 4032);
            p.create_file(dataset, b"records", records.as_bytes())
                .unwrap();
            prior
        };
        // The writer is closed; no probe process or reader has opened the member yet.
        let size_bytes = usize::try_from(fixture_bytes).unwrap();
        let snapshot = || File::open(&member).and_then(|f| capture(f, size_bytes));
        let before = snapshot().expect("read baseline fixture");
        assert_eq!(
            before.len(),
            size_bytes,
            "unexpected initial fixture length"
        );
        // Independently recover the fixture, without using the STATFS encoder.
        let (free, stamp) = {
            let reader = tidefs_local_member::MemberReader::open(&member, id).unwrap();
            let v = reader.recover_pool(0).unwrap();
            if stale {
                let g = previous.generation;
                assert_eq!(g.get() + 1, v.stamp().generation.get());
                let pair = v.root_pairs()[(g.get() % 2) as usize];
                let valid = tidefs_local_member::RootCopy::Valid(g);
                assert_eq!((pair.primary, pair.backup), (valid, valid));
            }
            (v.remaining_append_bytes() / 4096, v.stamp())
        };
        let ram: File = memfd_create(
            "tidefs-mount-probe",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .unwrap()
        .into();
        let size = 192u64 << 20;
        ram.set_len(size).unwrap();
        fcntl_add_seals(&ram, SealFlags::GROW | SealFlags::SHRINK).unwrap();
        let socket = t.path().join("fs.sock");
        let sockpath = socket.to_str().expect("UTF-8 TMPDIR required");
        assert!(
            !sockpath.contains(','),
            "QEMU socket path cannot contain a comma"
        );
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let serial = t.path().join("serial");
        let diag = t.path().join("qemu.stderr");
        let child = Command::new(
            env::var_os("TIDEFS_PROBE_QEMU").unwrap_or_else(|| "qemu-system-aarch64".into()),
        )
        .args([
            "-machine",
            "virt,memory-backend=ram",
            "-cpu",
            "cortex-a57",
            "-accel",
            "tcg",
            "-m",
            "192M",
            "-smp",
            "1",
            "-nodefaults",
            "-nic",
            "none",
            "-nographic",
            "-monitor",
            "none",
            "-serial",
            "stdio",
            "-object",
            &format!(
                "memory-backend-file,id=ram,share=on,size={size},mem-path=/proc/{}/fd/{}",
                std::process::id(),
                ram.as_raw_fd()
            ),
            "-kernel",
        ])
        .arg(kernel)
        .arg("-initrd")
        .arg(initrd)
        .args([
            "-append",
            &format!("console=ttyAMA0 rdinit=/init panic=-1 loglevel=4 tidefs_probe={mode}"),
            "-no-reboot",
            "-chardev",
            &format!("socket,id=fs,path={sockpath}"),
            "-device",
            if edit {
                "vhost-user-fs-pci,chardev=fs,tag=tidefs-edit,queue-size=16"
            } else {
                "vhost-user-fs-pci,chardev=fs,tag=tidefs-ro,queue-size=16"
            },
        ])
        .stdin(Stdio::piped())
        .stdout(File::create(&serial).unwrap())
        .stderr(File::create(&diag).unwrap())
        .spawn()
        .expect("start ARM64 QEMU");
        let end = Instant::now() + Duration::from_secs(45);
        let mut vm = Managed(child);
        let pid = vm.0.id();
        let backend = (|| -> io::Result<_> {
            let peer = loop {
                match listener.accept() {
                    Ok((p, _)) => break p,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < end => {
                        if let Some(status) = vm.0.try_wait()? {
                            return Err(io::Error::other(format!(
                                "QEMU exited before connecting: {status}"
                            )));
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => return Err(e),
                }
            };
            // Do not reap QEMU until the worker has checked SO_PEERCRED. Its
            // numeric PID must not become available to another process.
            let input = worker_input(b"TFS1", &[peer.as_fd(), ram.as_fd()])?;
            drop(peer);
            let worker_out = t.path().join("worker.stdout");
            let worker_err = t.path().join("worker.stderr");
            let rows = if probe == Probe::AliasRoom { 1 } else { 8 };
            let mut cmd = worker_command(input, &member, pid, size, rows);
            let selected = if stale { previous } else { stamp };
            if matches!(probe, Probe::CreateCut | Probe::HostHandoff) {
                cmd.args(["--allow-ops", "create,write"]);
            } else if matches!(probe, Probe::Pressure | Probe::Room) {
                cmd.args(["--allow-ops", "create,unlink"]);
            } else if probe == Probe::AliasRoom {
                cmd.args(["--allow-ops", "link,unlink"]);
            } else if probe == Probe::AliasWrite {
                cmd.args(["--allow-ops", "link,unlink,write"]);
            } else if probe == Probe::Headroom {
                cmd.args(["--allow-ops", "write,link,resize"]);
            } else if save {
                cmd.args(["--allow-ops", "resize,write,rename"]);
            } else if edit {
                cmd.arg(format!("--allow-{mode}"));
            } else {
                cmd.arg("--expected-root-digest");
            }
            cmd.arg(
                selected
                    .digest
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
            );
            let mut worker = Managed(
                cmd.stdout(File::create(&worker_out)?)
                    .stderr(File::create(&worker_err)?)
                    .spawn()?,
            );
            if stale {
                let status = worker.wait_until(end)?;
                let msg = log(&worker_err)?;
                if status.success()
                    || !msg.contains("RootDigestMismatch")
                    || !log(&worker_out)?.is_empty()
                {
                    return Err(io::Error::other(format!(
                        "expected stale {mode} refusal; worker {status}: {msg}"
                    )));
                }
                return Ok(None);
            }
            // PID 1 holds the mount and cannot continue until the writer attempt
            // finishes. No timing assumption about how quickly the guest unmounts.
            loop {
                if log(&serial)?.lines().any(|l| l == "TIDEFS-LOCK:waiting") {
                    break;
                }
                if let Some(status) = worker.0.try_wait()? {
                    return Err(io::Error::other(format!(
                        "worker {status} before mounted lock check: {}",
                        log(&worker_err)?
                    )));
                }
                if Instant::now() >= end {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "guest did not reach mounted lock check",
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
            check_import(&member, id, LockStage::Mounted)?;
            if probe == Probe::HostHandoff {
                fuse_handoff::refuse(
                    &asset("TIDEFS_PROBE_TIDEFSCTL"),
                    &member,
                    id,
                    dataset,
                    stamp.generation.get(),
                    stamp.digest,
                    fuse_handoff::Mode::Edit,
                    "MemberBusy",
                )?;
            }
            vm.0.stdin
                .take()
                .ok_or_else(|| io::Error::other("missing guest serial input"))?
                .write_all(b"writer-busy\n")?;
            if let Some(done) = completed {
                use std::os::unix::process::ExitStatusExt;
                let expected = format!("TIDEFS-MOUNT:{done}");
                loop {
                    let trace = log(&serial)?;
                    if trace.lines().any(|l| l == expected) {
                        break;
                    }
                    if worker.0.try_wait()?.is_some()
                        || vm.0.try_wait()?.is_some()
                        || Instant::now() >= end
                    {
                        return Err(io::Error::other(format!(
                            "completion marker missing: {}, guest: {trace}",
                            log(&worker_err)?
                        )));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                worker.0.kill()?;
                if worker.0.wait()?.signal() != Some(9) {
                    return Err(io::Error::other("writer did not die by SIGKILL"));
                }
                return Ok(None);
            }
            let status = worker.wait_until(end)?;
            let diag = log(&worker_err)?;
            if !status.success() || !diag.is_empty() {
                return Err(io::Error::other(format!("worker {status}: {diag}")));
            }
            read_bases(&log(&worker_out)?).map(Some)
        })();
        if backend.is_err() || cut || stale {
            let _ = vm.0.kill();
        }
        let status = vm.wait_until(end);
        let serial = log(&serial).unwrap();
        let diag = log(&diag).unwrap();
        let after = snapshot();
        let unchanged = after
            .as_ref()
            .is_ok_and(|bytes| same_member(size_bytes, &before, bytes));
        if stale {
            assert!(matches!(backend, Ok(None)), "{backend:?}");
            assert!(
                !serial
                    .lines()
                    .filter_map(|s| s.trim_end().strip_prefix("TIDEFS-MOUNT:"))
                    .any(|m| m.ends_with("-synced") || m.ends_with("-matched") || m == "guest-ok"),
                "{serial}"
            );
            assert!(unchanged, "refused {mode} changed member bytes");
            return;
        }
        let lock_trace = serial
            .lines()
            .filter_map(|s| s.strip_prefix("TIDEFS-LOCK:"));
        if cut {
            use tidefs_local_member::{AttachedNamespace, Error};
            let marks = serial
                .lines()
                .filter_map(|s| s.strip_prefix("TIDEFS-MOUNT:"));
            assert!(
                matches!(backend, Ok(None))
                    && marks.eq([format!("{mode}-mounted").as_str(), completed.unwrap()])
                    && lock_trace.eq(["waiting", "continued"]),
                "{mode} cut: {backend:?}; QEMU {status:?} {diag}; guest {serial}"
            );
            if matches!(
                probe,
                Probe::WriteCut | Probe::LinkCut | Probe::CreateCut | Probe::AliasRoom
            ) {
                let reader = tidefs_local_member::MemberReader::open(&member, id).unwrap();
                let recovered = reader.recover_pool(stamp.generation.get() + 2).unwrap();
                let after = recovered.remaining_append_bytes() / 4096;
                assert!(after < free, "{mode} did not consume append frames");
                if probe == Probe::AliasRoom {
                    // Each of the twelve name-only links costs four frames on this fixture.
                    let full = free.checked_sub(12 * 4).unwrap();
                    assert!(full > 0);
                    assert_eq!(after + 2 * 4, full); // unlink one alias, then link again
                    assert!(space_matches(&serial, &[free, full, full, after]),
                        "directory ENOSPC must not consume frames: {free} -> {full} -> {full} -> {after}; guest {serial}");
                    eprintln!("directory ENOSPC left {full} frames and 53 inode slots free");
                } else {
                    assert!(
                        space_matches(&serial, &[free, after]),
                        "{mode}: expected free frames {free} -> {after}; guest {serial}"
                    );
                }
                eprintln!("mounted {mode} statfs: free frames {free} -> {after}, matched recovered allocator");
            }
            let mut view =
                AttachedNamespace::read_only(&member, id, dataset, stamp.generation.get() + 2)
                    .unwrap();
            if probe == Probe::Room {
                assert_eq!(view.entries().unwrap().len(), 9);
                for name in (0..6).map(|i| format!("held{i}")).chain(["retry".into()]) {
                    let file = view.lookup_entry(name.as_bytes()).unwrap();
                    assert_eq!((file.size, file.links), (0, 1));
                }
                assert!(matches!(view.lookup(b"held6"), Err(Error::NameNotFound)));
                assert!(matches!(view.lookup(b"held7"), Err(Error::NameNotFound)));
                let other = view.lookup(b"other").unwrap();
                assert_eq!(view.read(other, 0, 6).unwrap(), b"second");
                assert_eq!(view.lookup_entry(b"records").unwrap().size, 4032);
                eprintln!("mounted lookup limit: held hit, missing ENOENT, new hit ENOMEM; exclusive retry recovered and refused neighbor read");
                return;
            }
            if probe == Probe::Pressure {
                let other = view.lookup_entry(b"other").unwrap();
                assert_eq!((other.size, other.links), (0, 1));
                let records = view.lookup(b"records").unwrap();
                let expected: String = (0..63).map(|i| format!("{i:04}\0{:059}", i + 1)).collect();
                assert_eq!(view.read(records, 0, 4096).unwrap(), expected.as_bytes());
                assert!(matches!(view.lookup(b"scratch"), Err(Error::NameNotFound)));
                assert_eq!(view.entries().unwrap().len(), 2);
                eprintln!("mounted pin pressure: 130 creates and unlinks, detached six bytes survived, replacement and neighbor recovered");
                return;
            }
            if probe == Probe::AliasWrite {
                let a = view.lookup_entry(b"alias").unwrap();
                let twin = view.lookup_entry(b"twin").unwrap();
                assert_ne!(a.inode, twin.inode);
                assert_eq!((a.links, twin.links), (1, 1));
                assert_eq!(view.read(a.inode, 0, 8).unwrap(), b"secoX\0Z");
                assert_eq!(view.read(twin.inode, 0, 8).unwrap(), b"second");
                assert!(matches!(view.lookup(b"other"), Err(Error::NameNotFound)));
                assert_eq!(view.lookup_entry(b"records").unwrap().size, 4032);
                assert_eq!(view.entries().unwrap().len(), 3);
                eprintln!("mounted alias write: old descriptor and alias have new bytes; independent twin preserved after worker loss");
                return;
            }
            if probe == Probe::CreateCut {
                let fresh = view.lookup_entry(b"fresh").unwrap();
                assert_eq!((fresh.size, fresh.links), (811, 1));
                let expected = (0..811).map(|i| (i * 13 + 1) as u8).collect::<Vec<_>>();
                assert_eq!(view.read(fresh.inode, 0, 4096).unwrap(), expected);
                let records = view.lookup_entry(b"records").unwrap();
                assert_ne!(fresh.inode, records.inode);
                let bytes = (0..63)
                    .map(|i| format!("{i:04}\0{:059}", i + 1))
                    .collect::<String>();
                assert_eq!(view.read(records.inode, 0, 4096).unwrap(), bytes.as_bytes());
                let other = view.lookup_entry(b"other").unwrap();
                assert_eq!(view.read(other.inode, 0, 4096).unwrap(), b"second");
                assert_eq!(view.entries().unwrap().len(), 3);
                eprintln!("mounted create: recovered exclusive new file and both neighbors after file and directory fsync");
                return;
            }
            if save {
                let expected = (0..1301).map(|i| (i * 19 + 5) as u8).collect::<Vec<_>>();
                let dst = view.lookup_entry(b"other").unwrap();
                if probe == Probe::StageCut {
                    let stage = view.lookup_entry(b"records").unwrap();
                    assert_ne!(stage.inode, dst.inode);
                    assert_eq!(view.read(stage.inode, 0, 4096).unwrap(), expected);
                    assert_eq!(view.read(dst.inode, 0, 4096).unwrap(), b"second");
                    assert_eq!(view.entries().unwrap().len(), 2);
                    eprintln!("mounted stage: recovered synced staging bytes and unchanged destination before rename");
                } else {
                    assert!(matches!(view.lookup(b"records"), Err(Error::NameNotFound)));
                    assert_eq!(view.read(dst.inode, 0, 4096).unwrap(), expected);
                    assert_eq!(view.entries().unwrap().len(), 1);
                    eprintln!("mounted install: recovered replacement after directory sync; old guest reader preserved");
                }
                return;
            }
            if probe == Probe::AliasRoom {
                let file = view.lookup_entry(b"retry").unwrap();
                assert_eq!((file.size, file.links), (6, 13));
                for i in 0..12 {
                    let alias = view
                        .lookup_entry(format!("alias{i:02}").as_bytes())
                        .unwrap();
                    assert_eq!((alias.inode, alias.links), (file.inode, 13));
                }
                assert_eq!(view.read(file.inode, 0, 7).unwrap(), b"second");
                assert!(matches!(view.lookup(b"other"), Err(Error::NameNotFound)));
                assert_eq!(view.lookup_entry(b"records").unwrap().size, 4032);
                assert_eq!(view.entries().unwrap().len(), 14);
                eprintln!("mounted alias limits: one lookup row, fourteen names; refused name absent, thirteen links recovered after retry");
                return;
            }
            if probe == Probe::Headroom {
                let other = view.lookup_entry(b"other").unwrap();
                let alias = view.lookup_entry(b"alias").unwrap();
                assert_eq!((alias.inode, alias.links, other.links), (other.inode, 2, 2));
                assert_eq!(view.read(alias.inode, 0, 7).unwrap(), b"first!");
                assert_eq!(view.entries().unwrap().len(), 3);
                assert_eq!(view.lookup_entry(b"records").unwrap().size, 4032);
                let reader = tidefs_local_member::MemberReader::open(&member, id).unwrap();
                assert_eq!(
                    reader
                        .recover_pool(stamp.generation.get() + 2)
                        .unwrap()
                        .remaining_append_bytes(),
                    0
                );
                eprintln!("mounted headroom: exact-fit link consumed final frames; same-length resize succeeded, shrink and grow refused, six bytes recovered");
                return;
            }
            if probe == Probe::LinkCut {
                let records = view.lookup_entry(b"records").unwrap();
                let alias = view.lookup_entry(b"alias").unwrap();
                assert_eq!(alias.inode, records.inode);
                assert_eq!((records.links, alias.links), (2, 2));
                let expected = (0..63)
                    .map(|i| format!("{i:04}\0{:059}", i + 1))
                    .collect::<String>();
                assert_eq!(
                    view.read(alias.inode, 0, 4096).unwrap(),
                    expected.as_bytes()
                );
                let other = view.lookup_entry(b"other").unwrap();
                assert_ne!(other.inode, alias.inode);
                assert_eq!(other.links, 1);
                assert_eq!(view.read(other.inode, 0, 16).unwrap(), b"second");
                assert_eq!(view.entries().unwrap().len(), 3);
                eprintln!("mounted link: recovered two names for one inode after directory fsync and worker loss");
                return;
            }
            if write || resize {
                let mut expected = (0..63)
                    .map(|i| format!("{i:04}\0{:059}", i + 1))
                    .collect::<String>()
                    .into_bytes();
                if resize {
                    expected.truncate(157);
                    expected.resize(1027, 0);
                } else {
                    for (i, b) in expected[193..290].iter_mut().enumerate() {
                        *b = (i * 43) as u8;
                    }
                }
                let records = view.lookup(b"records").unwrap();
                assert_eq!(view.read(records, 0, 4096).unwrap(), expected);
                let other = view.lookup(b"other").unwrap();
                assert_eq!(view.read(other, 0, 16).unwrap(), b"second");
                assert_eq!(view.entries().unwrap().len(), 2);
                if resize {
                    eprintln!("mounted resize: killed worker with file open after fsync; recovered prefix and zero-filled regrowth");
                    return;
                }
                eprintln!("mounted write: killed worker with file open after fsync; recovered exact 4032 bytes and neighbor");
                return;
            }
            assert!(matches!(view.lookup(b"records"), Err(Error::NameNotFound)));
            let n = view.lookup(b"other").unwrap();
            let expected: String = (0..63).map(|i| format!("{i:04}\0{:059}", i + 1)).collect();
            assert_eq!(view.read(n, 0, 4096).unwrap(), expected.as_bytes());
            assert_eq!(view.entries().unwrap().len(), 1);
            eprintln!("mounted rename: killed worker after directory fsync; recovered only the replacement with all 4032 bytes");
            return;
        }
        if probe == Probe::HostHandoff {
            let marks = serial
                .lines()
                .filter_map(|s| s.strip_prefix("TIDEFS-MOUNT:"));
            assert!(
                matches!(backend, Ok(Some(_)))
                    && status.as_ref().is_ok_and(ExitStatus::success)
                    && diag.is_empty()
                    && marks.eq(["handoff-mounted", "handoff-synced", "unmounted", "guest-ok"])
                    && lock_trace.eq(["waiting", "continued"]),
                "handoff: {backend:?}; QEMU {status:?} {diag}; guest {serial}"
            );
            let ids = serial
                .lines()
                .filter_map(|s| s.strip_prefix("TIDEFS-HANDOFF-INODE:"))
                .map(|s| s.parse::<u64>().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids.len(), 1);
            fuse_handoff::take_over(
                &asset("TIDEFS_PROBE_TIDEFSCTL"),
                &member,
                id,
                dataset,
                stamp,
                ids[0],
            )
            .unwrap();
            eprintln!("mounted handoff: guest unmounted; host FUSE refused stale reads and edits; a pinned reader excluded the writer, then the writer updated and renamed the guest inode");
            return;
        }
        if edit {
            let marks = serial
                .lines()
                .filter_map(|s| s.strip_prefix("TIDEFS-MOUNT:"));
            assert!(backend.is_ok() && status.as_ref().is_ok_and(ExitStatus::success) && diag.is_empty() && marks.eq(["unlink-mounted","unlink-synced","unmounted","guest-ok"]) && lock_trace.eq(["waiting","continued"]),"unlink probe: backend={backend:?}, QEMU={status:?}, stderr={diag}, serial={serial}");
            use tidefs_local_member::{AttachedNamespace, Error};
            let mut view =
                AttachedNamespace::read_only(&member, id, dataset, stamp.generation.get() + 2)
                    .unwrap();
            assert!(matches!(view.lookup(b"other"), Err(Error::NameNotFound)));
            let n = view.lookup(b"records").unwrap();
            let expected: String = (0..63).map(|i| format!("{i:04}\0{:059}", i + 1)).collect();
            assert_eq!(view.read(n, 0, 4096).unwrap(), expected.as_bytes());
            eprintln!("mounted unlink: name absent, detached fd read, directory fsync, exact neighbor after recovery");
            return;
        }
        let prior = lock_trace.eq(["waiting", "continued"])
            && space_matches(&serial, &[free])
            && accepted(
                &serial,
                backend.is_ok(),
                status.as_ref().is_ok_and(ExitStatus::success),
                diag.is_empty(),
            );
        let passed = verdict(prior, unchanged);
        let member_read_error = after.err();
        assert!(passed,"mounted probe failed: backend={backend:?}, QEMU={status:?}, member unchanged={unchanged}, member read error={member_read_error:?}\nQEMU stderr:\n{diag}\nguest serial:\n{serial}");
        // A successful import may publish ownership; it must follow the unchanged-byte check.
        check_import(&member, id, LockStage::AfterShutdown).unwrap();
        eprintln!("mounted probe: read-only mount, exact bytes, unmount, guest poweroff; writer busy while mounted, imported after shutdown; backend={backend:?}, QEMU exit 0, empty stderr; free frames={free}; {size_bytes} member bytes unchanged");
    }
}
