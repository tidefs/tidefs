// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::AppError;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct TempBackingFile {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl TempBackingFile {
    pub(crate) fn new() -> Result<Self, AppError> {
        let dir = tempfile::tempdir()
            .map_err(|e| AppError::new(format!("create private backing directory: {e}")))?;
        let path = dir.path().join("backing.img");
        Ok(Self { _dir: dir, path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn remove(&self) -> Result<bool, AppError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(!self.path.exists()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(err) => Err(AppError::new(format!(
                "remove backing file `{}`: {err}",
                self.path.display()
            ))),
        }
    }
}
