// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use std::{
        io::{self, Read},
        path::Path,
    };
    use tidefs_canonical_frame::{overwrite_arena::Identity, DatasetId};
    use tidefs_pool_import::overwrite_arena::compact_qa::parse_id;
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [member, target, locks, sockets, name, pool, dev, dataset] = args.as_slice() else {
        return Err("tidefs-compact-qa-mount <member> <target> <locks> <sockets> <compact-qa-name> <pool> <dev> <dataset> < <key>".into());
    };
    let mut key = Vec::with_capacity(33);
    io::stdin()
        .lock()
        .take(33)
        .read_to_end(&mut key)
        .map_err(|e| e.to_string())?;
    let key = key
        .try_into()
        .map_err(|_| "compact key must contain exactly 32 bytes")?;
    tidefs_posix_filesystem_adapter_daemon::compact_qa_mount::run(
        Path::new(member),
        Path::new(target),
        Path::new(locks),
        Path::new(sockets),
        name,
        Identity {
            pool: parse_id(pool)?,
            member: parse_id(dev)?,
        },
        DatasetId(parse_id(dataset)?),
        &key,
    )
}

#[cfg(not(target_os = "linux"))]
fn main() {
    std::process::exit(1);
}
