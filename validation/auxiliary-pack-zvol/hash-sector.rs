// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Hash one descriptor body for the disposable root-topology fixture.
use std::io::{self, Read, Write};

fn main() -> io::Result<()> {
    let mut body = Vec::new();
    io::stdin().take(4065).read_to_end(&mut body)?;
    if body.len() != 4064 {
        return Err(io::Error::other("expected a 4064-byte root sector body"));
    }
    io::stdout().write_all(blake3::hash(&body).as_bytes())
}
