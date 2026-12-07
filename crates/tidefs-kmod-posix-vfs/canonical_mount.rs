// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux bridge for the canonical file-backed read-only profile. The shared
//! storage verifier owns format, retained selection, and namespace admission.
use core::{
    ffi::{c_int, c_void},
    num::NonZeroU64,
};
use kernel::{
    alloc::{flags::GFP_KERNEL, KVec},
    error::{code, Result},
};

#[path = "../tidefs-canonical-frame/src/fs_graph.rs"]
mod fs_graph;
#[path = "../tidefs-canonical-frame/src/leaf_wire.rs"]
mod leaf_wire;
#[path = "../tidefs-canonical-frame/src/member_label.rs"]
mod member_label;
#[path = "../tidefs-canonical-frame/src/namespace_wire.rs"]
mod namespace_wire;
#[path = "../tidefs-canonical-frame/src/root_history.rs"]
mod root_history;
#[path = "../tidefs-canonical-frame/src/root_wire.rs"]
mod root_wire;
#[path = "../tidefs-canonical-frame/src/wire.rs"]
mod wire;

use fs_graph::{GraphError, Request, Workspace, MAX_MARKS};
use leaf_wire::{Edge, Tree};
use member_label::MemberIdentity;
use wire::{DatasetId, FrameRef, FRAME_BYTES};
type Sector = [u8; FRAME_BYTES];

unsafe extern "C" {
    fn tidefs_canon_sector(ctx: *mut c_void, offset: u64, sector: *mut u8) -> c_int;
    fn tidefs_canon_name(ctx: *mut c_void, name: *const u8, len: usize, ino: u64) -> c_int;
    fn tidefs_canon_bind(
        ctx: *mut c_void,
        ino: u64,
        offset: u64,
        version: u64,
        size: u32,
        digest: *const u8,
    ) -> c_int;
}

fn parse_hex<const N: usize>(digits: &[u8]) -> Option<[u8; N]> {
    if digits.len() != 2 * N {
        return None;
    }
    let mut out = [0; N];
    let hex = |b| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    for (x, p) in out.iter_mut().zip(digits.chunks_exact(2)) {
        *x = (hex(p[0])? << 4) | hex(p[1])?;
    }
    Some(out)
}

fn request(arg: &[u8]) -> Option<Request> {
    let mut fields = arg.split(|&b| b == b'/');
    let pool = parse_hex(fields.next()?)?;
    let member = parse_hex(fields.next()?)?;
    let dataset = DatasetId(parse_hex(fields.next()?)?);
    let root_digest = parse_hex(fields.next()?)?;
    if fields.next().is_some() {
        return None;
    }
    Some(Request {
        identity: MemberIdentity { pool, member },
        dataset,
        root_digest,
    })
}

fn hash(buf: &[u8]) -> [u8; 32] {
    *crate::blake3::hash(buf).as_bytes()
}

fn import(ctx: *mut c_void, capacity: u64, req: Request) -> Result<()> {
    // Do not put media or the retained-placement arena on the kernel stack.
    let mut buf = KVec::from_elem(0u8, 3 * FRAME_BYTES, GFP_KERNEL)?;
    let sectors: &mut [Sector; 3] = buf
        .as_mut_slice()
        .as_chunks_mut::<FRAME_BYTES>()
        .0
        .try_into()
        .unwrap();
    let mut marks = KVec::from_elem(None, MAX_MARKS, GFP_KERNEL)?;
    let read = |off, s: &mut Sector| {
        kernel::error::to_result(unsafe { tidefs_canon_sector(ctx, off, s.as_mut_ptr()) })
    };
    let namespace = fs_graph::inspect(
        capacity,
        req,
        Workspace {
            sectors,
            marks: marks.as_mut_slice(),
        },
        |off, s| read(off, s).map_err(|_| GraphError::Io),
        hash,
    )
    .map_err(|e| match e {
        GraphError::Io | GraphError::InvalidFrame => code::EIO,
        GraphError::UnsupportedProfile => {
            kernel::error::Error::from_errno(-(kernel::bindings::EOPNOTSUPP as c_int))
        }
        GraphError::StaleRoot => {
            kernel::error::Error::from_errno(-(kernel::bindings::ESTALE as c_int))
        }
        GraphError::MissingFilesystem => code::ENOENT,
        GraphError::Workspace => code::ENOMEM,
        _ => code::EINVAL,
    })?;
    let s = &mut sectors[0];
    let payload = |p: Edge, s: &'_ mut Sector| -> Result<()> {
        read(p.offset, s)?;
        wire::verify_with_hash(&p.frame, s, hash)
            .map(|_| ())
            .map_err(|_| code::EIO)
    };
    // Populate an unpublished C-owned mount only after retained admission.
    payload(namespace.names, s)?;
    for row in Tree::Names
        .rows(&s[64..64 + namespace.names.frame.payload_len as usize])
        .map_err(|_| code::EIO)?
    {
        let (name, n) = namespace_wire::name_row(row, namespace.names.frame.key.version)
            .map_err(|_| code::EIO)?;
        kernel::error::to_result(unsafe {
            tidefs_canon_name(ctx, name.as_ptr(), name.len(), n.get())
        })?;
    }
    payload(namespace.inodes, s)?;
    for row in Tree::Inodes
        .rows(&s[64..64 + namespace.inodes.frame.payload_len as usize])
        .map_err(|_| code::EIO)?
    {
        let (ino, edge) =
            namespace_wire::inode_row(row, req.dataset, namespace.inodes.frame.key.version, None)
                .map_err(|_| code::EIO)?;
        let r = edge.frame;
        kernel::error::to_result(unsafe {
            tidefs_canon_bind(
                ctx,
                ino.get(),
                edge.offset,
                r.key.version,
                r.payload_len,
                r.digest.as_ptr(),
            )
        })?;
    }
    Ok(())
}

/// The C caller holds an unpublished superblock, a live lower inode pin,
/// bounded input bytes, and an output for one dataset ID.
#[no_mangle]
unsafe extern "C" fn tidefs_canon_import(
    ctx: *mut c_void,
    capacity: u64,
    arg: *const u8,
    len: usize,
    dataset: *mut u8,
) -> c_int {
    let Some(req) = request(unsafe { core::slice::from_raw_parts(arg, len) }) else {
        return code::EINVAL.to_errno();
    };
    match import(ctx, capacity, req) {
        Ok(()) => {
            unsafe { core::ptr::copy_nonoverlapping(req.dataset.0.as_ptr(), dataset, 16) };
            0
        }
        Err(e) => e.to_errno(),
    }
}

/// Verify the entire frame before the read callback can copy any data out.
#[no_mangle]
unsafe extern "C" fn tidefs_canon_verify(
    sector: *const Sector,
    dataset: *const [u8; 16],
    ino: u64,
    version: u64,
    len: u32,
    digest: *const [u8; 32],
) -> c_int {
    let (Some(ino), Some(version)) = (NonZeroU64::new(ino), NonZeroU64::new(version)) else {
        return code::EIO.to_errno();
    };
    let r = FrameRef {
        key: namespace_wire::data_key(DatasetId(unsafe { *dataset }), ino, version),
        payload_len: len,
        digest: unsafe { *digest },
    };
    if wire::verify_with_hash(&r, unsafe { &*sector }, hash).is_ok() {
        0
    } else {
        code::EIO.to_errno()
    }
}
