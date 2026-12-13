// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Non-evicting, single-PUT S3 mirror. Never list or delete; never use S3
//! to acknowledge a client write. curl supplies TLS and Signature Version 4.
use crate::{Error, PackId, PackedFrame, FRAME_BYTES};
use rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    fs::{fcntl_getfl, fcntl_setfl, OFlags},
};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io,
    os::{fd::AsFd, unix::fs::{MetadataExt, OpenOptionsExt}},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

// SigV4 must sign the actual payload even on curl versions that do not
// calculate this S3 header for streamed stdin. GET has an empty payload.
const EMPTY_PAYLOAD: &str =
    "x-amz-content-sha256: e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
pub struct S3Mirror {
    pub(crate) read_fallback: bool,
    base: String,
    region: String,
    netrc: PathBuf,
}
fn bad(reason: &'static str) -> Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason).into()
}
fn atom(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}
const STOP_POLL: Duration = Duration::from_millis(25);

pub(crate) fn mirror_running(stop: &AtomicBool) -> Result<(), Error> {
    let stopped = stop.load(Ordering::Acquire);
    if !include!("mirror_continue.in") {
        return Err(Error::WriterFenced);
    }
    Ok(())
}

type TransferCheck<'a> = &'a dyn Fn() -> Result<(), Error>;

fn running(check: Option<TransferCheck<'_>>) -> Result<(), Error> {
    check.map_or(Ok(()), |check| check())
}

// Single-range foreground reads retain their blocking pipe and curl timeout.
// A split read shares an absolute deadline through the child reaping path.
fn pipe_io<F: AsFd, T>(
    pipe: &F,
    events: PollFlags,
    check: Option<TransferCheck<'_>>,
    mut op: impl FnMut(&F) -> io::Result<T>,
) -> Result<T, Error> {
    loop {
        running(check)?;
        match op(pipe) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if check.is_some() && e.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [PollFd::new(pipe, events)];
                let timeout = Timespec { tv_sec: 0, tv_nsec: STOP_POLL.subsec_nanos().into() };
                match poll(&mut fds, Some(&timeout)) {
                    Ok(_) | Err(rustix::io::Errno::INTR) => (),
                    Err(e) => return Err(io::Error::from(e).into()),
                }
            }
            Err(e) => return Err(e.into()),
            Ok(value) => return Ok(value),
        }
    }
}

fn nonblocking(pipe: &impl AsFd, check: Option<TransferCheck<'_>>) -> io::Result<()> {
    if check.is_some() {
        fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?;
    }
    Ok(())
}

fn status_code(suffix: &[u8]) -> u16 {
    std::str::from_utf8(suffix)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

impl S3Mirror {
    /// Path-style base URL includes the pre-existing bucket and optional
    /// prefix. No credentials in URLs or inherited proxies/configuration.
    pub fn new(base: &str, region: &str, netrc: &Path) -> Result<Self, Error> {
        let (scheme, rest) = base.split_once("://").ok_or(bad("missing S3 scheme"))?;
        let (host, path) = rest.split_once('/').ok_or(bad("missing S3 bucket"))?;
        let (hostname, port) = host
            .split_once(':')
            .map_or((host, None), |(h, p)| (h, Some(p)));
        if base.len() > 2048
            || !(scheme == "https" || scheme == "http" && hostname == "127.0.0.1")
            || !hostname.split('.').all(|s| atom(s) && !s.contains('_'))
            || port.is_some_and(|p| p.parse::<u16>().map_or(true, |v| v == 0))
            || !path.split('/').all(atom)
            || !region
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || region.is_empty()
            || region.len() > 64
        {
            return Err(bad("invalid S3 endpoint, prefix or region"));
        }
        // curl opens the netrc by name. Resolve the parent once and require
        // custody of every component of the path we actually give the child.
        if !netrc.is_absolute() {
            return Err(bad("use an absolute S3 netrc path"));
        }
        let parent = netrc
            .parent()
            .ok_or(bad("invalid S3 netrc parent"))?
            .canonicalize()?;
        let uid = rustix::process::geteuid().as_raw();
        for p in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let m = std::fs::symlink_metadata(p)?;
            if !m.is_dir()
                || (m.uid() != 0 && m.uid() != uid)
                || (m.mode() & 0o022 != 0 && (p == parent || m.mode() & 0o1000 == 0))
            {
                return Err(bad("S3 netrc path must stay under operator custody"));
            }
        }
        let netrc = parent.join(netrc.file_name().ok_or(bad("invalid S3 netrc name"))?);
        Self::check_credentials(&netrc)?;
        Ok(Self {
            read_fallback: false,
            base: base.into(),
            region: region.into(),
            netrc,
        })
    }
    fn check_credentials(netrc: &Path) -> Result<(), Error> {
        let m = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(netrc)?
            .metadata()?;
        if !m.is_file()
            || m.uid() != rustix::process::geteuid().as_raw()
            || m.mode() & 0o077 != 0
            || m.len() == 0
            || m.len() > 16384
        {
            return Err(bad("use an absolute, private, owner-held S3 netrc file"));
        }
        Ok(())
    }
    /// Permit bounded signed range reads when both local routes fail.
    pub fn with_read_fallback(mut self) -> Self {
        self.read_fallback = true;
        self
    }
    pub(crate) fn fetch_frames(&self, first: &PackedFrame, second: Option<&PackedFrame>) -> Result<Vec<u8>, Error> {
        let Some(next) = second else { return self.fetch_range(first, None, None) };
        if first.adjacent_at(next, 1) {
            return self.fetch_range(first, Some(next), None);
        }
        if first.pack() == next.pack() {
            return Err(Error::InvalidPack);
        }
        // Both replies belong to one foreground attempt. Keep the existing
        // owner permit and deadline until the second child has exited.
        let deadline = Instant::now() + Duration::from_secs(2);
        let check = || {
            if Instant::now() < deadline {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::TimedOut).into())
            }
        };
        let mut reply = self.fetch_range(first, None, Some(&check))?;
        reply.extend(self.fetch_range(next, None, Some(&check))?);
        check()?;
        Ok(reply)
    }

    fn fetch_range(&self, first: &PackedFrame, second: Option<&PackedFrame>, check: Option<TransferCheck<'_>>) -> Result<Vec<u8>, Error> {
        let expected_len = FRAME_BYTES * (1 + usize::from(second.is_some()));
        let start = (u64::from(first.slot()) + 1) * FRAME_BYTES as u64;
        let mut get = self.command(first.pack())?;
        get.args([
            "--header",
            EMPTY_PAYLOAD,
            "--max-time",
            "2",
            "--range",
            &format!("{}-{}", start, start + expected_len as u64 - 1),
            "--max-filesize",
            &expected_len.to_string(),
        ]);
        let (exit, code, got) = Self::response(get, expected_len, None, check)?;
        let ok = exit.success();
        if !include!("remote_read_get.in") {
            return Err(Error::InvalidPack);
        }
        tidefs_canonical_frame::verify(&first.expected(), &got[..FRAME_BYTES])?;
        if let Some(row) = second {
            tidefs_canonical_frame::verify(&row.expected(), &got[FRAME_BYTES..])?;
        }
        Ok(got)
    }
    fn command(&self, id: PackId) -> Result<Command, Error> {
        Self::check_credentials(&self.netrc)?;
        let mut cmd = Command::new("/usr/bin/curl");
        cmd.env_clear()
            .args([
                "--disable",
                "--silent",
                "--fail",
                "--globoff",
                "--proto",
                "=https,http",
                "--noproxy",
                "*",
                "--connect-timeout",
                "2",
                "--max-time",
                "12",
                "--aws-sigv4",
                &format!("aws:amz:{}:s3", self.region),
                "--netrc-file",
            ])
            .arg(&self.netrc)
            .args([
                "--header",
                "Accept-Encoding: identity",
                "--write-out",
                "%{response_code}",
                "--url",
                &format!("{}/{}", self.base, id.name()),
            ])
            .stderr(Stdio::null());
        Ok(cmd)
    }
    fn response(
        cmd: Command,
        limit: usize,
        payload: Option<&[u8]>,
        check: Option<TransferCheck<'_>>,
    ) -> Result<(ExitStatus, u16, Vec<u8>), Error> {
        let mut data = Vec::new();
        let (exit, seen) = Self::transfer(cmd, limit, payload, check, |_, chunk| {
            data.extend_from_slice(chunk);
        })?;
        let Some(end) = seen.checked_sub(3) else {
            return Ok((exit, 0, vec![]));
        };
        let status = status_code(&data[end..]);
        data.truncate(end);
        Ok((exit, status, data))
    }

    /// Consume at most the allowed response bytes and status suffix. No
    /// diagnostic includes credentials, URLs, response content or subprocess stderr.
    fn transfer(
        mut cmd: Command,
        limit: usize,
        payload: Option<&[u8]>,
        check: Option<TransferCheck<'_>>,
        consume: impl FnMut(usize, &[u8]),
    ) -> Result<(ExitStatus, usize), Error> {
        running(check)?;
        let mut child = cmd
            .stdin(if payload.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .spawn()?;
        let result = Self::exchange(&mut child, limit, payload, check, consume);
        if result.is_err() {
            // This thread owns the precise child until wait reaps it. Never
            // signal by a saved PID, or try to undo an uncertain remote PUT.
            let _ = child.kill();
            child.wait()?;
        }
        result
    }

    fn exchange(
        child: &mut Child,
        limit: usize,
        payload: Option<&[u8]>,
        check: Option<TransferCheck<'_>>,
        mut consume: impl FnMut(usize, &[u8]),
    ) -> Result<(ExitStatus, usize), Error> {
        if let Some(mut bytes) = payload {
            // curl --data-binary @- consumes stdin through EOF before it
            // submits a request or writes its response. Drop the pipe here.
            let input = child.stdin.take().expect("piped upload input");
            nonblocking(&input, check)?;
            while !bytes.is_empty() {
                match pipe_io(&input, PollFlags::OUT, check, |pipe| {
                    rustix::io::write(pipe.as_fd(), bytes).map_err(Into::into)
                }) {
                    Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero).into()),
                    Ok(n) => bytes = &bytes[n..],
                    // Read status even if curl exited early, preserving the
                    // ambiguous PUT readback rule for a still-running job.
                    Err(Error::Io(e)) if e.kind() == io::ErrorKind::BrokenPipe => break,
                    Err(e) => return Err(e),
                }
            }
        }
        let output = child.stdout.take().expect("piped curl output");
        nonblocking(&output, check)?;
        let mut seen = 0;
        let mut buf = [0u8; 8192];
        loop {
            let cap = buf.len().min(limit + 4 - seen);
            let n = pipe_io(&output, PollFlags::IN, check, |pipe| {
                rustix::io::read(pipe.as_fd(), &mut buf[..cap]).map_err(Into::into)
            })?;
            if n == 0 {
                break;
            }
            if seen + n > limit + 3 {
                return Err(bad("oversized or unreadable S3 response"));
            }
            consume(seen, &buf[..n]);
            seen += n;
        }
        let exit = if check.is_none() {
            child.wait()?
        } else {
            loop {
                running(check)?;
                if let Some(exit) = child.try_wait()? {
                    break exit;
                }
                thread::park_timeout(STOP_POLL);
            }
        };
        Ok((exit, seen))
    }
    fn verify_readback(&self, id: PackId, expected: &[u8], check: TransferCheck<'_>) -> Result<(), Error> {
        let mut get = self.command(id)?;
        get.args([
            "--header",
            EMPTY_PAYLOAD,
            "--max-filesize",
            &expected.len().to_string(),
        ]);
        let mut same_bytes = true;
        let mut status = [0; 3];
        let (exit, seen) = Self::transfer(get, expected.len(), None, Some(check), |offset, chunk| {
            // curl appends the three status digits after the body. The
            // expected length fixes that boundary even when a read splits it.
            let body = chunk.len().min(expected.len().saturating_sub(offset));
            if body != 0 {
                same_bytes &= chunk[..body] == expected[offset..offset + body];
            }
            let at = (offset + body).saturating_sub(expected.len());
            status[at..at + chunk.len() - body].copy_from_slice(&chunk[body..]);
        })?;
        check()?;
        let ok = exit.success();
        let code = status_code(&status);
        let exact = seen == expected.len() + 3 && same_bytes;
        if !include!("mirror_get.in") {
            return Err(bad("S3 object readback did not match the sealed pack"));
        }
        Ok(())
    }
    pub(crate) fn mirror(&self, id: PackId, expected: &[u8], check: TransferCheck<'_>) -> Result<(), Error> {
        // Sign and send the same verified bytes. A second read from even
        // the pinned inode could differ from what the worker checked.
        let mut put = self.command(id)?;
        put.args([
            "--header",
            &format!("x-amz-content-sha256: {:x}", Sha256::digest(expected)),
            "--header",
            "If-None-Match: *",
            "--header",
            "Content-Type: application/octet-stream",
            "--header",
            &format!("Content-Length: {}", expected.len()),
            // Older curl signs an empty payload for --upload-file stdin.
            // --data-binary makes the bounded bytes available to its signer.
            "--request",
            "PUT",
            "--data-binary",
            "@-",
        ]);
        let (_, code, _) = Self::response(put, 1024, Some(expected), Some(check))?;
        if !matches!(code, 0 | 200 | 412 | 500..=599) {
            return Err(bad("S3 conditional PUT was refused"));
        }
        // Also resolve an ambiguous PUT or a collision by a fresh GET. No HEAD,
        // ETag or upload response alone is evidence of verified bytes.
        self.verify_readback(id, expected, check)
    }
}
