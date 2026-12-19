// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::{io::{self, Read}, path::Path};
use tidefs_canonical_frame::{overwrite_arena::Identity, DatasetId};
use tidefs_pool_import::overwrite_arena::seed::create_fixture;

fn id(value: &str) -> Option<[u8; 16]> {
    let bytes = value.as_bytes();
    if bytes.len() != 32 || !bytes.iter().all(u8::is_ascii_hexdigit) { return None; }
    let mut id = [0; 16];
    for (index, item) in id.iter_mut().enumerate() {
        *item = u8::from_str_radix(&value[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(id)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let usage = || io::Error::new(io::ErrorKind::InvalidInput,
        "tidefs-arena-seed <new-member> <arena-qa-name> <pool-hex> <member-hex> <dataset-hex> <4..262144-grains> [--four-files] < <32-byte-key-file>");
    let four = args.last().is_some_and(|arg| arg == "--four-files");
    let args = if four { &args[..args.len() - 1] } else { &args };
    let [path, name, pool, member, dataset, grains] = args else { return Err(usage().into()); };
    let identity = Identity { pool: id(pool).ok_or_else(usage)?, member: id(member).ok_or_else(usage)? };
    let dataset = DatasetId(id(dataset).ok_or_else(usage)?);
    let grains = grains.parse().map_err(|_| usage())?;
    let mut key = Vec::with_capacity(33);
    io::stdin().lock().take(33).read_to_end(&mut key)?;
    let key: [u8; 32] = key.try_into().map_err(|_| usage())?;
    create_fixture(Path::new(path), name, identity, dataset, &key, grains, four).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(())
}
