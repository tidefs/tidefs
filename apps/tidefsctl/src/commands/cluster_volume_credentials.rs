// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Host-local key custody and offline signing. A signed leaf is not enrollment.
use super::{bad, private, read_der};
use clap::{Subcommand, ValueEnum};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, PublicKeyData, PKCS_ED25519,
};
use rustix::fs::{open, renameat_with, Mode, OFlags, RenameFlags};
use rustls::{pki_types::ServerName, server::ParsedCertificate};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};
use time::{Duration, OffsetDateTime};
use zeroize::Zeroizing;

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Create a dedicated offline signer (ca.der and ca.key)
    InitCa {
        /// New absolute bundle directory under an existing owner-only directory
        out: PathBuf,
        /// A unique label for this deployment's offline signer
        #[arg(long)]
        name: String,
        /// CA lifetime in days
        #[arg(long, default_value_t = 3650, value_parser = clap::value_parser!(u32).range(1..=3650))]
        days: u32,
    },
    /// Generate a host-local Ed25519 key and a shareable PKCS#10 request
    Request {
        /// New absolute bundle directory under an existing owner-only directory
        out: PathBuf,
    },
    /// Issue a directly signed leaf for a verified public request; does not enroll it
    Issue {
        /// New absolute bundle directory under an existing owner-only directory
        out: PathBuf,
        /// Offline directory created by init-ca (never copy ca.key to a node)
        #[arg(long)]
        ca: PathBuf,
        /// Public request.der from the host that owns the private key
        #[arg(long)]
        request: PathBuf,
        /// Certificate role to approve for this request
        #[arg(long, value_enum)]
        role: Role,
        /// Exact DNS name or IP from the deployment (required for server roles)
        #[arg(long)]
        name: Option<String>,
        /// Leaf lifetime in days (must fit within the selected CA lifetime)
        #[arg(long, default_value_t = 365, value_parser = clap::value_parser!(u32).range(1..=3650))]
        days: u32,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Role {
    Consensus,
    Service,
    Holder,
    FrameSource,
}

// The parent is pinned before staging. Even a concurrent rename of an
// ancestor cannot redirect the private files or the final no-replace rename.
fn private_dir(path: &Path) -> io::Result<File> {
    let dir = File::from(open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    if !private(&dir.metadata()?) {
        return Err(bad("expected an owner-only directory"));
    }
    Ok(dir)
}

fn pinned_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn publish(out: &Path, write: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let (parent, name) = out
        .parent()
        .zip(out.file_name())
        .filter(|_| out.is_absolute())
        .ok_or_else(|| bad("output bundle must have a new absolute directory name"))?;
    let parent = private_dir(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".volume-credentials-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(pinned_path(&parent))?;
    write(stage.path())?;
    File::open(stage.path())?.sync_all()?;
    renameat_with(
        &parent,
        stage.path().file_name().expect("temporary directory name"),
        &parent,
        name,
        RenameFlags::NOREPLACE,
    )?;
    let _ = stage.keep();
    parent.sync_all().map_err(|e| {
        io::Error::other(format!(
            "bundle was named but parent sync failed; inspect {} before retrying: {e}",
            out.display()
        ))
    })
}

fn save(dir: &Path, name: &str, data: &[u8], mode: u32) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(dir.join(name))?;
    f.write_all(data)?;
    f.sync_all()
}

fn params(
    name: &str,
    san: Option<&str>,
    days: u32,
    now: OffsetDateTime,
) -> io::Result<CertificateParams> {
    let mut params = CertificateParams::new(san.into_iter().map(str::to_owned).collect::<Vec<_>>())
        .map_err(io::Error::other)?;
    params.distinguished_name.push(DnType::CommonName, name);
    let mut serial = [0; 20];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut serial)
        .map_err(|_| io::Error::other("could not generate a certificate serial number"))?;
    serial[0] = (serial[0] & 0x3f) | 0x40;
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    params.not_before = now - Duration::minutes(5);
    params.not_after = now + Duration::days(i64::from(days));
    Ok(params)
}

fn init_ca(out: &Path, name: &str, days: u32) -> io::Result<()> {
    if name.trim().is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
        return Err(bad(
            "signer name must be nonempty and at most 128 bytes, without control characters",
        ));
    }
    let key = KeyPair::generate_for(&PKCS_ED25519).map_err(io::Error::other)?;
    let mut params = params(name, None, days, OffsetDateTime::now_utc())?;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca = params.self_signed(&key).map_err(io::Error::other)?;
    publish(out, |stage| {
        save(stage, "ca.key", &Zeroizing::new(key.serialize_der()), 0o600)?;
        save(stage, "ca.der", ca.der().as_ref(), 0o644)
    })
}

fn make_request(out: &Path) -> io::Result<()> {
    let key = KeyPair::generate_for(&PKCS_ED25519).map_err(io::Error::other)?;
    let mut params = CertificateParams::default();
    params
        .distinguished_name
        .push(DnType::CommonName, "TideFS block key request");
    let request = params.serialize_request(&key).map_err(io::Error::other)?;
    publish(out, |stage| {
        save(
            stage,
            "private.key",
            &Zeroizing::new(key.serialize_der()),
            0o600,
        )?;
        save(stage, "request.der", request.der().as_ref(), 0o644)
    })
}

fn issue(
    out: &Path,
    ca: &Path,
    request: &Path,
    role: Role,
    name: Option<&str>,
    days: u32,
) -> io::Result<()> {
    match (role, name) {
        (Role::Holder, None) => {}
        (Role::Consensus | Role::Service | Role::FrameSource, Some(name)) => {
            ServerName::try_from(name).map_err(io::Error::other)?;
        }
        _ => return Err(bad(
            "--name is required for consensus, service and frame-source and forbidden for holder",
        )),
    }
    // Decode and verify the proof of possession, but never copy the request's
    // subject or usages into the leaf. The offline operator chooses those.
    let request = CertificateSigningRequestParams::from_der(&read_der(request, false)?.into())
        .map_err(|e| io::Error::other(format!("invalid signed certificate request: {e}")))?;
    if request.public_key.algorithm() != &PKCS_ED25519 || request.public_key.der_bytes().len() != 32
    {
        return Err(bad("expected an Ed25519 certificate request"));
    }
    let signer = private_dir(ca)?;
    let ca = pinned_path(&signer);
    let ca_der = read_der(&ca.join("ca.der"), false)?.into();
    let ca_params = CertificateParams::from_ca_cert_der(&ca_der).map_err(io::Error::other)?;
    let ca_key = Zeroizing::new(read_der(&ca.join("ca.key"), true)?);
    let key = KeyPair::try_from(ca_key.as_slice()).map_err(io::Error::other)?;
    let ca_spki = ParsedCertificate::try_from(&ca_der).map_err(io::Error::other)?;
    if ca_spki.subject_public_key_info().as_ref() != key.public_key_der() {
        return Err(bad("offline signer key does not match ca.der"));
    }
    if key.algorithm() != &PKCS_ED25519 || key.public_key_raw() == request.public_key.der_bytes() {
        return Err(bad(
            "offline signer and leaf must have distinct Ed25519 keys",
        ));
    }
    if ca_params.is_ca != IsCa::Ca(BasicConstraints::Constrained(0))
        || !ca_params.key_usages.contains(&KeyUsagePurpose::KeyCertSign)
    {
        return Err(bad(
            "expected a dedicated TideFS offline CA with no subordinate signers",
        ));
    }
    let now = OffsetDateTime::now_utc();
    let mut leaf = params(name.unwrap_or("TideFS block holder"), name, days, now)?;
    if ca_params.not_before > now || ca_params.not_after < leaf.not_after {
        return Err(bad(
            "leaf lifetime does not fit the offline CA; check the clock and --days",
        ));
    }
    leaf.not_before = leaf.not_before.max(ca_params.not_before);
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = match role {
        Role::Consensus | Role::FrameSource => vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ],
        Role::Service => vec![ExtendedKeyUsagePurpose::ServerAuth],
        Role::Holder => vec![ExtendedKeyUsagePurpose::ClientAuth],
    };
    // rcgen needs the issuing subject and key, not another published root.
    let issuer = ca_params.self_signed(&key).map_err(io::Error::other)?;
    let leaf = leaf
        .signed_by(&request.public_key, &issuer, &key)
        .map_err(io::Error::other)?;
    publish(out, |stage| {
        save(stage, "leaf.der", leaf.der().as_ref(), 0o644)
    })
}

pub(in crate::commands::cluster) fn run(command: Command) -> io::Result<()> {
    let out = match command {
        Command::InitCa { out, name, days } => {
            init_ca(&out, &name, days)?;
            out
        }
        Command::Request { out } => {
            make_request(&out)?;
            out
        }
        Command::Issue {
            out,
            ca,
            request,
            role,
            name,
            days,
        } => {
            issue(&out, &ca, &request, role, name.as_deref(), days)?;
            out
        }
    };
    println!("Credential bundle: {}", out.display());
    Ok(())
}
