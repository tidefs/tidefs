// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Non-evicting, single-PUT S3 mirror. Never list or delete; never use S3
//! to acknowledge a client write. curl supplies TLS and Signature Version 4.
use crate::{Error, PackId, PackedFrame, FRAME_BYTES};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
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
pub(crate) enum RangeReply {
    Frame(Vec<u8>),
    Unavailable,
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
    /// Permit one foreground signed range GET after a local pack read fails.
    pub fn with_read_fallback(mut self) -> Self {
        self.read_fallback = true;
        self
    }
    pub(crate) fn fetch_frame(&self, p: &PackedFrame) -> Result<RangeReply, Error> {
        let start = (u64::from(p.slot()) + 1) * FRAME_BYTES as u64;
        let mut get = self.command(p.pack())?;
        get.args([
            "--header",
            EMPTY_PAYLOAD,
            "--max-time",
            "2",
            "--range",
            &format!("{}-{}", start, start + FRAME_BYTES as u64 - 1),
            "--max-filesize",
            &FRAME_BYTES.to_string(),
        ]);
        let (exit, code, got) = Self::response(get, FRAME_BYTES, None)?;
        // curl exit 28 is a transport timeout. HTTP 503 also describes
        // service availability, unlike a missing or invalid object.
        if exit.code() == Some(28) || code == 503 {
            return Ok(RangeReply::Unavailable);
        }
        let ok = exit.success();
        if !include!("remote_read_get.in") {
            return Err(Error::InvalidPack);
        }
        Ok(RangeReply::Frame(
            tidefs_canonical_frame::verify(&p.expected(), &got)?.to_vec(),
        ))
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
    /// Return the status suffix and at most the allowed response bytes. No
    /// diagnostic includes credentials, URLs, response content or subprocess stderr.
    fn response(
        mut cmd: Command,
        limit: usize,
        payload: Option<&[u8]>,
    ) -> Result<(ExitStatus, u16, Vec<u8>), Error> {
        let mut child = cmd
            .stdin(if payload.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .spawn()?;
        if let Some(bytes) = payload {
            // curl --data-binary @- consumes stdin through EOF before it
            // submits a request or writes its response. Drop the pipe here.
            let write = child.stdin.take().expect("piped upload input").write_all(bytes);
            if let Err(error) = write {
                // An early curl exit closes stdin. Read its bounded response
                // and retain the existing ambiguous-PUT readback behavior.
                if error.kind() != io::ErrorKind::BrokenPipe {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            }
        }
        let mut data = Vec::new();
        let read = child
            .stdout
            .take()
            .unwrap()
            .take(limit as u64 + 4)
            .read_to_end(&mut data);
        if read.is_err() || data.len() > limit + 3 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(bad("oversized or unreadable S3 response"));
        }
        let exit = child.wait()?;
        if data.len() < 3 {
            return Ok((exit, 0, vec![]));
        }
        let suffix = data.split_off(data.len() - 3);
        let status = std::str::from_utf8(&suffix)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        Ok((exit, status, data))
    }
    fn full_get(&self, id: PackId, limit: usize) -> Result<(ExitStatus, u16, Vec<u8>), Error> {
        let mut get = self.command(id)?;
        get.args([
            "--header",
            EMPTY_PAYLOAD,
            "--max-filesize",
            &limit.to_string(),
        ]);
        Self::response(get, limit, None)
    }
    pub(crate) fn mirror(&self, id: PackId, expected: &[u8]) -> Result<(), Error> {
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
        let (_, code, _) = Self::response(put, 1024, Some(expected))?;
        if !matches!(code, 0 | 200 | 412 | 500..=599) {
            return Err(bad("S3 conditional PUT was refused"));
        }
        // Also resolve an ambiguous PUT or a collision by a fresh GET. No HEAD,
        // ETag or upload response alone is evidence of verified bytes.
        let (exit, code, got) = self.full_get(id, expected.len())?;
        let ok = exit.success();
        if !include!("mirror_get.in") {
            return Err(bad("S3 object readback did not match the sealed pack"));
        }
        Ok(())
    }
}
