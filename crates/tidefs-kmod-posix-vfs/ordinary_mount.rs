// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select and authenticate an ordinary named filesystem and examine its namespace.
mod content;
mod directory;
mod envelope;
mod namespace;
mod write;

use crate::{
    blake3,
    ordinary::{self, catalog::TargetKind, receipt::admit_pool_root, Member},
    root_authentication_wire as wire,
};
use core::{cell::UnsafeCell, ffi::c_void, slice, str};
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

fn verify_root(
    member: &Member,
    target: &str,
    key: &[u8; 32],
    writable: bool,
    owned: bool,
) -> Result<(namespace::Namespace, write::Ranges, Option<write::Writer>)> {
    let (pool, name) = split_target(target)?;
    let held = admit_pool_root(member, pool, writable)?;
    let (_, reference) = ordinary::catalog::resolve(
        held.bytes.as_slice(),
        name,
        held.id.device_guid,
        held.next,
        TargetKind::Filesystem,
        writable,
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
    let objects = held.objects();
    let head = write::read_head(&objects, reference.id)?;
    if head != 0 && (writable || !owned) {
        return Err(ordinary::unsupported());
    }
    let namespace = envelope::verify(&objects, reference.id, &root, auth)?;
    let ranges = write::Ranges::read_selected(&objects, reference.id, &root, &namespace, head)?;
    let writer = if writable {
        for entry in 0..write::MAX_RANGES as u64 {
            for name in [
                &wire::intent_entry_name(entry)[..],
                &wire::intent_data_name(entry)[..],
            ] {
                if held
                    .index
                    .contains(envelope::metadata_key(reference.id, name))
                {
                    return Err(ordinary::unsupported());
                }
            }
        }
        Some(write::Writer::new(
            ordinary::append::RawAppend::from_held(&held)?,
            reference.id,
            &root,
            namespace.max_data_version(),
        )?)
    } else {
        None
    };
    Ok((namespace, ranges, writer))
}

unsafe extern "C" {
    fn tidefs_ordinary_owner_release(owner: *mut c_void);
    fn tidefs_ordinary_owner_require_recovery(owner: *mut c_void);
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
    ranges: write::Ranges,
    // An owned member pointer is pinned by _owned until kill_sb. Only the
    // writable view uses it for I/O after verification; the C mutex orders
    // all access to writer, including reads of its published data.
    borrowed: *const Member,
    writer: UnsafeCell<Option<write::Writer>>,
    _member: Option<Member>,
    _owned: Option<OwnedMount>,
}

impl Drop for Mount {
    fn drop(&mut self) {
        if let Some(owner) = &self._owned {
            if self
                .writer
                .get_mut()
                .as_ref()
                .is_some_and(write::Writer::needs_recovery)
            {
                // SAFETY: this mount still owns the reservation. Record the
                // fence before its destructor releases the final borrow.
                unsafe { tidefs_ordinary_owner_require_recovery(owner.0) };
            }
        }
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_claim_pool(
    input: *mut c_void,
    name: *const u8,
    len: usize,
    writable: bool,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the C worker pins the file, name and writable output.
    let rc: Result<()> = unsafe {
        (|| {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let member = Member::claim_file(input, writable)?;
            admit_pool_root(&member, name, writable)?;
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
    writable: bool,
    out: *mut *mut c_void,
) -> i32 {
    // Construct the guard before any fallible operation. The caller transfers
    // exactly one reservation, including if reading or allocating fails.
    let owned = OwnedMount(owner);
    let rc: Result<()> = unsafe {
        (move || {
            let name =
                str::from_utf8(slice::from_raw_parts(name, len)).map_err(|_| code::EINVAL)?;
            let borrowed = member.cast::<Member>();
            let (namespace, ranges, writer) = verify_root(&*borrowed, name, &*key, writable, true)?;
            *out = KBox::into_raw(KBox::new(
                Mount {
                    namespace,
                    ranges,
                    borrowed,
                    writer: UnsafeCell::new(writer),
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
            let member = Member::claim_file(input, false)?;
            let (namespace, ranges, writer) = verify_root(&member, name, &*key, false, false)?;
            *out = KBox::into_raw(KBox::new(
                Mount {
                    namespace,
                    ranges,
                    borrowed: core::ptr::null(),
                    writer: UnsafeCell::new(writer),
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
    // SAFETY: C pins the superblock and holds its ordinary writable I/O
    // lock when there is a writer. Published bytes are never changed.
    let state = unsafe { &*mount.cast::<Mount>() };
    let result = match unsafe { &*state.writer.get() } {
        Some(writer) => writer.segment(&state.namespace, n, offset, len),
        None => state.ranges.segment(&state.namespace, n, offset, len),
    };
    match result {
        Ok((data, n)) => {
            unsafe { *ptr = data.map_or(core::ptr::null(), |b| b.as_ptr()) };
            n as isize
        }
        Err(e) => e.to_errno() as isize,
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_write(
    mount: *const c_void,
    inode: u64,
    offset: u64,
    bytes: *const u8,
    len: usize,
    timestamp: u64,
) -> i32 {
    // SAFETY: the C caller pins the bounded buffer and the exclusive mount
    // reservation, and orders every writer access under its I/O mutex.
    let result = unsafe {
        let state = &*mount.cast::<Mount>();
        match &mut *state.writer.get() {
            Some(writer) => writer.overwrite(
                &*state.borrowed,
                &state.namespace,
                inode,
                offset,
                slice::from_raw_parts(bytes, len),
                timestamp,
            ),
            None => Err(code::EROFS),
        }
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}

#[no_mangle]
unsafe extern "C" fn tidefs_ordinary_check(mount: *const c_void, datasync: bool) -> i32 {
    // SAFETY: C pins the superblock and orders access under the I/O mutex.
    let writer = unsafe { &*(*mount.cast::<Mount>()).writer.get() };
    writer
        .as_ref()
        .map_or(Ok(()), |writer| writer.sync(datasync))
        .map_or_else(|e| e.to_errno(), |()| 0)
}
