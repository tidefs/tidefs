// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::path::Path;

pub(crate) fn load_node_credential(
    path: &Path,
) -> Result<tidefs_auth::NodePrivateCredential, String> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("read local node credential {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "local node credential {} is not a regular file",
            path.display()
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "local node credential {} grants group or other permissions",
            path.display()
        ));
    }
    let mut bytes = std::fs::read(path)
        .map_err(|error| format!("read local node credential {}: {error}", path.display()))?;
    let credential = tidefs_auth::NodePrivateCredential::decode_fixed(&bytes)
        .map_err(|error| format!("validate local node credential {}: {error}", path.display()));
    bytes.fill(0);
    credential
}

pub(crate) fn load_public_identity(
    path: &Path,
) -> Result<tidefs_auth::NodePublicIdentity, String> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        format!(
            "read trusted peer identity {}: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "trusted peer identity {} is not a regular file",
            path.display()
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| {
        format!(
            "read trusted peer identity {}: {error}",
            path.display()
        )
    })?;
    tidefs_auth::NodePublicIdentity::decode_fixed(&bytes).map_err(|error| {
        format!(
            "validate trusted peer identity {}: {error}",
            path.display()
        )
    })
}
