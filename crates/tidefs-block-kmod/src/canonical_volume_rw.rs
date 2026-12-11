// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    fs_graph, hash, leaf_wire, GraphError, Sector, Workspace, MAX_PLACEMENTS, VOLUME_SECTORS,
};
use super::{intent_wire, redo_layout};
use core::{ffi::c_void, ptr::NonNull};
use fs_graph::clean_writer::{CleanWriter, ExclusiveMember, OpenError, ReplayScratch, Scratch};
use kernel::alloc::{flags::GFP_KERNEL, KVVec};
use kernel::{
    bindings,
    error::{code, from_err_ptr},
    prelude::*,
};

unsafe extern "C" {
    fn tidefs_rw_requested() -> bool;
    fn tidefs_rw_open(fd: u32) -> *mut c_void;
    fn tidefs_rw_release(file: *mut c_void);
    fn tidefs_member_admit(
        file: *mut c_void,
        state: *mut c_void,
        run: unsafe extern "C" fn(*mut c_void),
    );
    fn tidefs_rw_sync(file: *mut c_void) -> i32;
    fn tidefs_rw_transfer(
        file: *mut c_void,
        offset: u64,
        buf: *const u8,
        count: usize,
        write: bool,
    ) -> i32;
    fn tidefs_rw_disk_add(state: *mut c_void, bytes: u64) -> *mut c_void;
    fn tidefs_rw_disk_del(disk: *mut c_void);
}

pub(crate) fn requested() -> bool {
    // SAFETY: immutable typed module parameter after module load.
    unsafe { tidefs_rw_requested() }
}

struct Lower(NonNull<c_void>);
impl Drop for Lower {
    fn drop(&mut self) {
        // SAFETY: only this owned port releases the fresh lower description.
        unsafe { tidefs_rw_release(self.0.as_ptr()) }
    }
}
impl ExclusiveMember for Lower {
    fn held(&self) -> bool {
        true
    }
    fn read(&mut self, offset: u64, out: &mut Sector) -> core::result::Result<(), GraphError> {
        // SAFETY: lower and unique writable sector remain live through synchronous I/O.
        self.read_run(offset, out)
    }
    fn read_run(&mut self, offset: u64, out: &mut [u8]) -> core::result::Result<(), GraphError> {
        if unsafe {
            tidefs_rw_transfer(self.0.as_ptr(), offset, out.as_mut_ptr(), out.len(), false)
        } == 0
        {
            Ok(())
        } else {
            Err(GraphError::Io)
        }
    }
    fn put(&mut self, offset: u64, image: &Sector) -> core::result::Result<(), GraphError> {
        // SAFETY: write=true can only read the given complete sector.
        self.put_run(offset, image)
    }
    fn put_run(&mut self, offset: u64, image: &[u8]) -> core::result::Result<(), GraphError> {
        if unsafe { tidefs_rw_transfer(self.0.as_ptr(), offset, image.as_ptr(), image.len(), true) }
            == 0
        {
            Ok(())
        } else {
            Err(GraphError::Io)
        }
    }
    fn sync(&mut self) -> core::result::Result<(), GraphError> {
        // SAFETY: the live local regular-file description is held exclusively.
        if unsafe { tidefs_rw_sync(self.0.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(GraphError::Io)
        }
    }
}

struct Memory {
    sectors: KVVec<u8>,
    marks: KVVec<Option<leaf_wire::Edge>>,
}
impl Memory {
    fn new() -> Result<Self> {
        Ok(Self {
            sectors: KVVec::from_elem(0, (4 + VOLUME_SECTORS) * super::FRAME_BYTES, GFP_KERNEL)?,
            marks: KVVec::from_elem(None, MAX_PLACEMENTS, GFP_KERNEL)?,
        })
    }
    fn scratch(&mut self) -> (&mut Sector, Scratch<'_>) {
        let (candidate, rest) = self
            .sectors
            .as_mut_slice()
            .as_chunks_mut::<{ super::FRAME_BYTES }>()
            .0
            .split_first_mut()
            .unwrap();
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

struct Admission<'a> {
    lower: Option<Lower>,
    bytes: u64,
    req: fs_graph::Request,
    mem: &'a mut Memory,
    result: Option<core::result::Result<CleanWriter<Lower>, OpenError>>,
}

unsafe extern "C" fn admit(state: *mut c_void) {
    // SAFETY: C lends this job exclusively to one callback and joins it
    // before returning to the thread that owns the job and scratch.
    let job = unsafe { &mut *state.cast::<Admission<'_>>() };
    if let Some(lower) = job.lower.take() {
        job.result = Some(CleanWriter::acquire(
            lower,
            job.bytes,
            job.req,
            job.mem.scratch().1,
            hash,
        ));
    }
}

struct State {
    mem: Memory,
    writer: CleanWriter<Lower>,
    replay: Option<KVVec<u8>>,
}

const REDO_SECTORS: usize = redo_layout::MAX_ROWS + 1;
const REPLAY_SECTORS: usize = intent_wire::LIMIT + 4 + 2 * REDO_SECTORS;

fn replay_scratch(bytes: &mut [u8]) -> ReplayScratch<'_> {
    let (writes, rest) = bytes
        .as_chunks_mut::<{ super::FRAME_BYTES }>()
        .0
        .split_at_mut(intent_wire::LIMIT);
    let (images, rest) = rest.split_at_mut(4);
    let (package, observed) = rest.split_at_mut(REDO_SECTORS);
    ReplayScratch {
        writes: writes.try_into().unwrap(),
        images: images
            .as_flattened_mut()
            .as_chunks_mut::<{ 2 * super::FRAME_BYTES }>()
            .0
            .try_into()
            .unwrap(),
        package: package.try_into().unwrap(),
        observed: observed.try_into().unwrap(),
    }
}

pub(crate) struct Disk {
    disk: NonNull<c_void>,
    // Drop the Rust context only after the Linux queue has stopped dispatching.
    _state: KBox<State>,
}
impl Drop for Disk {
    fn drop(&mut self) {
        // SAFETY: C owns the live gendisk and drains it synchronously.
        unsafe { tidefs_rw_disk_del(self.disk.as_ptr()) };
    }
}

fn map_open(e: OpenError) -> Error {
    match e {
        OpenError::Graph(GraphError::StaleRoot) => Error::from_errno(-(bindings::ESTALE as i32)),
        OpenError::Graph(GraphError::MissingFilesystem) => code::ENOENT,
        OpenError::Graph(GraphError::UnsupportedProfile) | OpenError::ShapeChange => {
            Error::from_errno(-(bindings::EOPNOTSUPP as i32))
        }
        OpenError::NoSpace => code::ENOSPC,
        OpenError::Clock => code::EOVERFLOW,
        OpenError::NotClean | OpenError::Graph(GraphError::NeedsReplay) => {
            Error::from_errno(-(bindings::EUCLEAN as i32))
        }
        _ => code::EIO,
    }
}

impl Disk {
    #[inline(never)] // Do not share the legacy module init stack frame.
    pub(crate) fn load(fd: u32, spec: &kernel::str::CStr) -> Result<Self> {
        let req = fs_graph::request(spec.to_bytes()).ok_or(code::EINVAL)?;
        let mut mem = Memory::new()?;
        // SAFETY: C verifies privilege, the lower backing profile, and takes
        // the advisory Linux flock on an independent file description.
        let file = from_err_ptr(unsafe { tidefs_rw_open(fd) })?;
        let lower = Lower(NonNull::new(file).ok_or(code::EIO)?);
        let bytes = unsafe { super::tidefs_block_lower_bytes(file) };
        let mut job = Admission {
            lower: Some(lower),
            bytes,
            req,
            mem: &mut mem,
            result: None,
        };
        // SAFETY: the owned file is held through the synchronous job; the
        // worker alone borrows job and its scratch until C joins it.
        unsafe { tidefs_member_admit(file, (&mut job as *mut Admission<'_>).cast(), admit) };
        let writer = job.result.take().ok_or(code::EIO)?.map_err(map_open)?;
        let bytes = writer.capacity();
        let replay = if writer.replayable() {
            Some(KVVec::from_elem(
                0,
                REPLAY_SECTORS * super::FRAME_BYTES,
                GFP_KERNEL,
            )?)
        } else {
            None
        };
        let mut state = KBox::new(
            State {
                mem,
                writer,
                replay,
            },
            GFP_KERNEL,
        )?;
        let raw = (&mut *state as *mut State).cast();
        // SAFETY: stable Box memory is uniquely borrowed by C only on the ordered
        // workqueue. An unsuccessful registration cannot retain a callback.
        let disk = from_err_ptr(unsafe { tidefs_rw_disk_add(raw, bytes) })?;
        Ok(Self {
            disk: NonNull::new(disk).ok_or(code::EIO)?,
            _state: state,
        })
    }
}

#[no_mangle]
unsafe extern "C" fn tidefs_rw_operate(
    state: *mut c_void,
    op: u32,
    offset: u64,
    buf: *mut Sector,
) -> i32 {
    // SAFETY: C provides live state and its disjoint, aligned-for-u8 buffer
    // only during its ordered worker callback; teardown drains that queue.
    let (state, buf) = unsafe { (&mut *state.cast::<State>(), &mut *buf) };
    let (candidate, scratch) = state.mem.scratch();
    let result = match (op, state.replay.as_mut()) {
        (0, Some(replay)) => state
            .writer
            .read_replayable(
                offset,
                buf,
                candidate,
                replay_scratch(replay.as_mut_slice()),
                hash,
            )
            .map_err(|_| code::EIO),
        (1, Some(replay)) => state
            .writer
            .write_replayable(
                offset,
                buf,
                scratch,
                candidate,
                replay_scratch(replay.as_mut_slice()),
                hash,
            )
            .map_err(map_open),
        (0, None) => state
            .writer
            .read(offset, buf, candidate, hash)
            .map_err(|_| code::EIO),
        (1, None) => state
            .writer
            .write_sector(offset, buf, scratch, candidate, hash)
            .map_err(map_open),
        (3, Some(replay)) => state
            .writer
            .checkpoint_replayable(
                scratch,
                candidate,
                replay_scratch(replay.as_mut_slice()),
                hash,
            )
            .map_err(map_open),
        (2, replay) => state
            .writer
            .flush(replay.map(|buf| replay_scratch(buf.as_mut_slice())), hash)
            .map_err(|_| code::EIO),
        _ => Err(Error::from_errno(-(bindings::EOPNOTSUPP as i32))),
    };
    result.map_or_else(|e| e.to_errno(), |()| 0)
}
