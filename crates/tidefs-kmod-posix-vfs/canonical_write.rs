// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use core::{cell::RefCell, ptr::NonNull};
use fs_graph::clean_writer::{
    DensePayload, DirectoryEdit, DirectoryEffect, ExclusiveMember, NamespaceWriter, OpenError,
    Rename, Scratch, WriteAt,
};
use kernel::{alloc::KBox, error::Error};

unsafe extern "C" {
    fn tc_put(ctx: *mut c_void, offset: u64, bytes: *const u8) -> c_int;
    fn tc_sync(ctx: *mut c_void) -> c_int;
    fn tc_check_wb_error(ctx: *mut c_void) -> c_int;
}

// C owns the lower file and its flock. It joins each work item before
// releasing the mount mutex, and drops this state before releasing the file.
struct Port(NonNull<c_void>);
impl ExclusiveMember for Port {
    fn held(&self) -> bool {
        true
    }
    fn read(&mut self, offset: u64, out: &mut Sector) -> core::result::Result<(), GraphError> {
        if unsafe { tidefs_canon_sector(self.0.as_ptr(), offset, out.as_mut_ptr()) } == 0 {
            Ok(())
        } else {
            Err(GraphError::Io)
        }
    }
    fn put(&mut self, offset: u64, image: &Sector) -> core::result::Result<(), GraphError> {
        if unsafe { tc_put(self.0.as_ptr(), offset, image.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(GraphError::Io)
        }
    }
    fn sync(&mut self) -> core::result::Result<(), GraphError> {
        if unsafe { tc_sync(self.0.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(GraphError::Io)
        }
    }
}
struct Memory {
    bytes: KVVec<u8>,
    marks: KVVec<Option<Edge>>,
}
impl Memory {
    fn new() -> Result<Self> {
        Ok(Self {
            bytes: KVVec::from_elem(0, (4 + VOLUME_SECTORS) * FRAME_BYTES, GFP_KERNEL)?,
            marks: KVVec::from_elem(None, MAX_MARKS, GFP_KERNEL)?,
        })
    }
    fn work(&mut self) -> (&mut Sector, Scratch<'_>) {
        let sectors = self.bytes.as_mut_slice().as_chunks_mut::<FRAME_BYTES>().0;
        let (candidate, rest) = sectors.split_first_mut().unwrap();
        let (graph, map) = rest.split_at_mut(3);
        (
            candidate,
            Scratch {
                graph: Workspace {
                    sectors: graph.try_into().unwrap(),
                    marks: self.marks.as_mut_slice(),
                },
                map: map.try_into().unwrap(),
            },
        )
    }
}
struct State {
    mem: Memory,
    owner: NamespaceWriter<Port>,
    memo: Option<KVVec<u8>>,
}

fn map(e: OpenError) -> Error {
    match e {
        OpenError::Graph(GraphError::StaleRoot) => {
            Error::from_errno(-(kernel::bindings::ESTALE as c_int))
        }
        OpenError::Graph(GraphError::MissingFilesystem) => code::ENOENT,
        OpenError::Graph(GraphError::UnsupportedProfile) | OpenError::ShapeChange => {
            Error::from_errno(-(kernel::bindings::EOPNOTSUPP as c_int))
        }
        OpenError::NotClean => Error::from_errno(-(kernel::bindings::EUCLEAN as c_int)),
        OpenError::NoSpace => code::ENOSPC,
        OpenError::NameMissing => code::ENOENT,
        OpenError::NameExists => code::EEXIST,
        OpenError::Clock => code::EOVERFLOW,
        _ => code::EIO,
    }
}

#[no_mangle]
unsafe extern "C" fn tc_writer_open(
    ctx: *mut c_void,
    capacity: u64,
    arg: *const u8,
    len: usize,
    recover: c_int,
    out: *mut *mut c_void,
) -> c_int {
    let run = || -> Result<_> {
        let req = fs_graph::request(unsafe { core::slice::from_raw_parts(arg, len) })
            .ok_or(code::EINVAL)?;
        let mut mem = Memory::new()?;
        let (candidate, work) = mem.work();
        let owner = NamespaceWriter::acquire(
            Port(NonNull::new(ctx).ok_or(code::EINVAL)?),
            capacity,
            req,
            work,
            candidate,
            recover != 0,
            hash,
        )
        .map_err(map)?;
        let memo = KVVec::from_elem(0, digest_memo::BYTES, GFP_KERNEL).ok();
        KBox::new(State { mem, owner, memo }, GFP_KERNEL).map_err(Into::into)
    };
    match run() {
        Ok(state) => {
            unsafe { *out = KBox::into_raw(state).cast() };
            0
        }
        Err(e) => e.to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tc_writer_drop(state: *mut c_void) {
    unsafe { drop(KBox::from_raw(state.cast::<State>())) };
}

#[repr(C)]
pub(super) struct Updated {
    offset: u64,
    version: u64,
    digest: [u8; 32],
}

#[no_mangle]
unsafe extern "C" fn tc_writer_edit(
    state: *mut c_void,
    ino: u64,
    bytes: *const u8,
    len: usize,
    offset: usize,
    expected_size: usize,
    out: *mut Updated,
) -> c_int {
    let state = unsafe { &mut *state.cast::<State>() };
    let Some(ino) = NonZeroU64::new(ino) else {
        return code::EINVAL.to_errno();
    };
    let (candidate, work) = state.mem.work();
    let memo = RefCell::new(digest_memo::Memo::new(
        state
            .memo
            .as_mut()
            .map_or(&mut [], |buf| buf.as_mut_slice()),
    ));
    let digest = |fresh: &[u8]| {
        memo.borrow_mut()
            .hash(fresh, |bytes| *crate::blake3::hash_sector_with_zero_chunks(bytes).as_bytes())
    };
    let result = if bytes.is_null() {
        state.owner.resize(ino, len, work, candidate, digest)
    } else {
        let data = unsafe { core::slice::from_raw_parts(bytes, len) };
        state.owner.write_at(
            ino,
            WriteAt {
                offset,
                expected_size,
                data,
            },
            work,
            candidate,
            digest,
        )
    };
    match result {
        Ok(edge) => {
            unsafe {
                *out = Updated {
                    offset: edge.offset,
                    version: edge.frame.key.version,
                    digest: edge.frame.digest,
                }
            };
            0
        }
        Err(e) => map(e).to_errno(),
    }
}

/// Modify a mount-private, initialized buffer under the inode's I/O lock.
/// The write input, if present, must be disjoint from the complete buffer.
#[no_mangle]
unsafe extern "C" fn tc_detached_edit(
    buffer: *mut Sector,
    old_len: usize,
    data: *const u8,
    len: usize,
    offset: usize,
) -> c_int {
    let Some(payload) = DensePayload::from_verified(unsafe { &mut *buffer }, old_len) else {
        return code::EIO.to_errno();
    };
    let size = if data.is_null() {
        payload.resize(len)
    } else {
        payload.write(offset, unsafe { core::slice::from_raw_parts(data, len) })
    };
    size.map_or_else(|| code::EIO.to_errno(), |n| n as c_int)
}

#[no_mangle]
unsafe extern "C" fn tc_writer_create(
    state: *mut c_void,
    name: *const u8,
    len: usize,
    max_ino: u64,
    out: *mut Updated,
) -> c_int {
    let state = unsafe { &mut *state.cast::<State>() };
    let name = unsafe { core::slice::from_raw_parts(name, len) };
    let (candidate, work) = state.mem.work();
    match state.owner.create(name, max_ino, work, candidate, hash) {
        Ok(data) => {
            unsafe {
                *out = Updated {
                    offset: data.offset,
                    version: data.frame.key.version,
                    digest: data.frame.digest,
                };
            }
            0
        }
        Err(e) => map(e).to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tc_writer_names(
    state: *mut c_void,
    from: *const u8,
    from_len: usize,
    to: *const u8,
    to_len: usize,
    source: u64,
    target: u64,
    mode: c_int,
) -> c_int {
    use namespace_wire::{RenameEffect, RenameMode};

    let state = unsafe { &mut *state.cast::<State>() };
    let Some(source) = NonZeroU64::new(source) else {
        return code::EINVAL.to_errno();
    };
    let from = if from.is_null() {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(from, from_len) }
    };
    let to = if to.is_null() {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(to, to_len) }
    };
    let edit = match mode {
        0..=2 => DirectoryEdit::Rename(Rename {
            from,
            to,
            source,
            target: NonZeroU64::new(target),
            mode: [
                RenameMode::Replace,
                RenameMode::NoReplace,
                RenameMode::Exchange,
            ][mode as usize],
        }),
        3 => DirectoryEdit::Link { to, inode: source },
        4 => DirectoryEdit::Unlink {
            name: from,
            inode: source,
        },
        _ => return code::EINVAL.to_errno(),
    };
    let (candidate, work) = state.mem.work();
    match state.owner.edit_directory(edit, work, candidate, hash) {
        Ok(DirectoryEffect::Rename(RenameEffect::Keep))
        | Ok(DirectoryEffect::Link | DirectoryEffect::Unlink) => 0,
        Ok(DirectoryEffect::Rename(RenameEffect::Move(_))) => 1,
        Ok(DirectoryEffect::Rename(RenameEffect::Swap)) => 2,
        Err(e) => map(e).to_errno(),
    }
}

#[no_mangle]
unsafe extern "C" fn tc_writer_sync(state: *mut c_void) -> c_int {
    let state = unsafe { &mut *state.cast::<State>() };
    state
        .owner
        .sync_confirmed(|port| unsafe { tc_check_wb_error(port.0.as_ptr()) } == 0)
        .map_or_else(|e| map(e).to_errno(), |()| 0)
}
