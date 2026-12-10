// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::{env, ffi::OsStr, io, path::Path, time::Duration};
use tidefs_guest_ring::{
    receive_file_handoff, serve_with_access, FileAccess, FileExportConfig, FileGrants,
    FileQueueBases, FileRamWindow, GuestOpenAbi,
};
use tidefs_local_member::{DatasetId, MemberIdentity};
fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}
fn hex<const N: usize>(v: &OsStr) -> io::Result<[u8; N]> {
    let bytes = v.as_encoded_bytes();
    if bytes.len() != N * 2 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(invalid("invalid hex ID or digest"));
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(std::str::from_utf8(&bytes[i * 2..i * 2 + 2]).unwrap(), 16).unwrap();
    }
    Ok(out)
}
fn number<T: std::str::FromStr>(v: &OsStr) -> io::Result<T> {
    v.to_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| invalid("invalid decimal argument"))
}
const USAGE: &str = concat!(
    "expected: MEMBER_PATH POOL_ID MEMBER_ID DATASET_ID MIN_GENERATION ",
    "VMM_PID GUEST_UID GUEST_GID GPA LENGTH FILE_OFFSET MAX_NODES [--expected-root-digest DIGEST | --allow-unlink|--allow-rename|--allow-write|--allow-resize|--allow-link|--allow-create EXACT_ROOT_DIGEST | --allow-ops OP[,OP...] EXACT_ROOT_DIGEST]"
);
pub(super) fn run() -> io::Result<FileQueueBases> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [path, pool, member, dataset, minimum, pid, uid, gid, gpa, len, offset, nodes, tail @ ..] =
        args.as_slice()
    else {
        return Err(invalid(USAGE));
    };
    let access = match tail {
        [] => FileAccess::ReadOnly(None),
        [flag, d] if flag == "--expected-root-digest" => FileAccess::ReadOnly(Some(hex(d)?)),
        [flag, ops, d] if flag == "--allow-ops" => FileAccess::Edit(
            ops.to_str()
                .and_then(FileGrants::parse)
                .ok_or_else(|| invalid(USAGE))?,
            hex(d)?,
        ),
        [flag, d] => {
            let op = match flag.to_str() {
                Some("--allow-create") => FileGrants::CREATE,
                Some("--allow-write") => FileGrants::WRITE,
                Some("--allow-resize") => FileGrants::RESIZE,
                Some("--allow-rename") => FileGrants::RENAME,
                Some("--allow-link") => FileGrants::LINK,
                Some("--allow-unlink") => FileGrants::UNLINK,
                _ => return Err(invalid(USAGE)),
            };
            FileAccess::Edit(op, hex(d)?)
        }
        _ => return Err(invalid(USAGE)),
    };
    let cfg = FileExportConfig {
        path: Path::new(path),
        member: MemberIdentity {
            pool: hex(pool)?,
            member: hex(member)?,
        },
        dataset: DatasetId(hex(dataset)?),
        minimum: number(minimum)?,
        guest_owner: (number(uid)?, number(gid)?),
        guest_open_abi: GuestOpenAbi::LinuxArm64,
        max_nodes: number(nodes)?,
    };
    let window = FileRamWindow {
        guest_base: number(gpa)?,
        len: number(len)?,
        file_offset: number(offset)?,
    };
    let (peer, ram) = receive_file_handoff(io::stdin(), number(pid)?, window)?;
    peer.set_read_timeout(Some(Duration::from_secs(10)))?;
    peer.set_write_timeout(Some(Duration::from_secs(10)))?;
    let bases = serve_with_access(peer, &ram, window, cfg, access)?;
    bases.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "peer disconnected before activation",
        )
    })
}
