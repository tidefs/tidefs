// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select and authenticate an ordinary named filesystem and examine its namespace.
mod content;
mod directory;
mod envelope;
mod namespace;

use crate::{
    blake3,
    ordinary::{self, catalog::TargetKind, receipt::admit_pool_root, Member},
    root_authentication_wire as wire,
};
use core::{ffi::c_void, slice, str};
use kernel::{alloc::KBox, error::code, prelude::*};

unsafe extern "C" {
    fn tidefs_ordinary_mac_matches(expected: *const u8, recorded: *const u8) -> bool;
}

fn key_rejected() -> Error {
    Error::from_errno(-(kernel::bindings::EKEYREJECTED as i32))
}

fn split_target(target: &str) -> Result<(&str, &str)> {
    let (pool, name) = target.split_once('/').ok_or(code::EINVAL)?;
    if pool.is_empty() || pool.len() > 63 || name.contains('@') {
        return Err(code::EINVAL);
    }
    ordinary::catalog_wire::validate_path(name).map_err(|_| code::EINVAL)?;
    Ok((pool, name))
}

fn verify_root(member: &Member, target: &str, key: &[u8; 32]) -> Result<namespace::Namespace> {
    let (pool, name) = split_target(target)?;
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

unsafe extern "C" {
    fn tidefs_ordinary_owner_release(owner: *mut c_void);
}

struct OwnedMount(*mut c_void);

impl Drop for OwnedMount {
    fn drop(&mut self) {
        // SAFETY: this token owns a C registry reservation.
        unsafe { tidefs_ordinary_owner_release(self.0) }
    }
}

struct Mount {
    namespace: namespace::Namespace,
    // Never used for I/O after verification; sole custody until kill_sb.
    _member: Option<Member>,
    _owned: Option<OwnedMount>,
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_claim_pool(
    input: *mut c_void,
    name: *const u8,
    len: usize,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the C worker pins the file, name and writable output.
    let rc: Result<()> = unsafe {
        (|| {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let member = Member::claim_file(input)?;
            admit_pool_root(&member, name, false)?;
            *out = KBox::into_raw(KBox::new(member, GFP_KERNEL)?).cast();
            Ok(())
        })()
    };
    rc.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_release_pool(member: *mut c_void) {
    // SAFETY: registry export owns the unique pointer and there are no borrowers.
    unsafe { drop(KBox::from_raw(member.cast::<Member>())) };
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_open_owned(
    member: *const c_void,
    owner: *mut c_void,
    name: *const u8,
    len: usize,
    key: *const [u8; 32],
    out: *mut *mut c_void,
) -> i32 {
    // Construct the guard before any fallible operation. The caller transfers
    // exactly one reservation, including if reading or allocating fails.
    let owned = OwnedMount(owner);
    let rc: Result<()> = unsafe {
        (move || {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let namespace = verify_root(&*member.cast::<Member>(), name, &*key)?;
            *out = KBox::into_raw(KBox::new(
                Mount {
                    namespace,
                    _member: None,
                    _owned: Some(owned),
                },
                GFP_KERNEL,
            )?)
            .cast();
            Ok(())
        })()
    };
    rc.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_open(
    input: *mut c_void,
    name: *const u8,
    len: usize,
    key: *const [u8; 32],
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the synchronous job pins its inputs and owns a writable out slot.
    let rc: Result<()> = unsafe {
        (|| {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let member = Member::claim_file(input)?;
            let namespace = verify_root(&member, name, &*key)?;
            *out = KBox::into_raw(KBox::new(
                Mount {
                    namespace,
                    _member: Some(member),
                    _owned: None,
                },
                GFP_KERNEL,
            )?)
            .cast();
            Ok(())
        })()
    };
    rc.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_close(mount: *mut c_void) {
    // SAFETY: only the superblock destructor (or failed context) owns this
    // pointer after VFS quiesces. Exactly one close owns the original KBox.
    if !mount.is_null() {
        unsafe { drop(KBox::from_raw(mount.cast::<Mount>())) };
    }
}

// All VFS readers borrow immutable namespace storage. They hold a superblock
// reference until consumption of any returned slice; teardown cannot race.
unsafe fn view<'a>(mount: *const c_void) -> &'a namespace::Namespace {
    unsafe { &(*mount.cast::<Mount>()).namespace }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_attr(
    mount: *const c_void,
    n: u64,
    out: *mut namespace::Attr,
) -> i32 {
    match unsafe { view(mount) }.attr(n) {
        Ok(attr) => {
            unsafe { *out = attr };
            0
        }
        Err(e) => e.to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_lookup(
    mount: *const c_void,
    parent: u64,
    name: *const u8,
    len: usize,
    out: *mut u64,
) -> i32 {
    match unsafe { view(mount).lookup(parent, slice::from_raw_parts(name, len)) } {
        Ok(n) => {
            unsafe { *out = n };
            0
        }
        Err(e) => e.to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_dirent(
    mount: *const c_void,
    parent: u64,
    index: usize,
    n: *mut u64,
    kind: *mut u32,
    ptr: *mut *const u8,
) -> i32 {
    match unsafe { view(mount) }.dirent(parent, index) {
        Ok(Some((target, ty, name))) => {
            unsafe {
                *n = target;
                *kind = ty;
                *ptr = name.as_ptr();
            }
            name.len() as i32
        }
        Ok(None) => 0,
        Err(e) => e.to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_segment(
    mount: *const c_void,
    n: u64,
    offset: u64,
    len: usize,
    ptr: *mut *const u8,
) -> isize {
    match unsafe { view(mount) }.segment(n, offset, len) {
        Ok((data, n)) => {
            unsafe { *ptr = data.map_or(core::ptr::null(), |b| b.as_ptr()) };
            n as isize
        }
        Err(e) => e.to_errno() as isize,
    }
}
