// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select and authenticate an ordinary named filesystem root. No namespace
//! can be published from this envelope alone.
mod envelope;

use crate::{
    blake3,
    ordinary::{self, catalog::TargetKind, receipt::admit_pool_root, Member},
    root_authentication_wire as wire,
};
use core::{ffi::c_void, slice, str};
use kernel::{error::code, prelude::*};

unsafe extern "C" {
    fn tidefs_ordinary_mac_matches(expected: *const u8, recorded: *const u8) -> bool;
}

fn key_rejected() -> Error {
    Error::from_errno(-(kernel::bindings::EKEYREJECTED as i32))
}

fn verify_root(member: &Member, target: &str, key: &[u8; 32]) -> Result<()> {
    let (pool, name) = target.split_once('/').ok_or(code::EINVAL)?;
    if pool.is_empty() || pool.len() > 63 || name.contains('@') {
        return Err(code::EINVAL);
    }
    ordinary::catalog_wire::validate_path(name).map_err(|_| code::EINVAL)?;
    let held = admit_pool_root(member, pool, false)?;
    let (_, reference) = ordinary::catalog::resolve(
        held.bytes.as_slice(),
        name,
        held.id.device_guid,
        held.next,
        TargetKind::Filesystem,
        false,
    )?;
    let object = held
        .objects()
        .locate(reference.key, reference.digest, false)?;
    let bytes = object.read(member, 192)?;
    let root = wire::Commit::decode(bytes.as_slice()).map_err(|error| match error {
        wire::FrameError::Invalid(_) => ordinary::dirty(),
        wire::FrameError::FutureVersion(_) => ordinary::unsupported(),
    })?;
    let auth = root.authentication.as_ref().ok_or_else(key_rejected)?;
    if auth.record_version != wire::ROOT_AUTHENTICATION_RECORD_VERSION
        || auth.algorithm_suite != wire::ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID
        || auth.policy_epoch != wire::ROOT_AUTHENTICATION_POLICY_EPOCH
    {
        return Err(ordinary::unsupported());
    }
    let mut transcript = [0; wire::TRANSCRIPT_BYTES];
    let mut at = 0;
    root.transcript(auth).feed(|bytes| {
        transcript[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    });
    let actual = blake3::keyed_hash_one_chunk(key, &transcript[..at]).ok_or(code::EIO)?;
    // SAFETY: both digest pointers refer to 32 initialized bytes for this call.
    if !unsafe { tidefs_ordinary_mac_matches(actual.as_bytes().as_ptr(), auth.code.as_ptr()) } {
        return Err(key_rejected());
    }
    if root.generation != reference.generation
        || root.transaction == 0
        || (root.manifest_entries == 0 && root.manifest_checksum == 0)
    {
        return Err(ordinary::dirty());
    }
    envelope::verify(&held.objects(), reference.id, &root, auth)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_vfs_check_root(
    input: *mut c_void,
    name: *const u8,
    len: usize,
    key: *const [u8; 32],
) -> i32 {
    // SAFETY: this synchronous job's C caller pins the file, the immutable
    // mount-context name, and a 32-byte key until the worker has joined.
    let rc: Result<()> = unsafe {
        (|| {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let member = Member::claim_file(input)?;
            verify_root(&member, name, &*key)?;
            Ok(())
        })()
    };
    match rc {
        Ok(()) => 0,
        Err(error) => error.to_errno(),
    }
}
