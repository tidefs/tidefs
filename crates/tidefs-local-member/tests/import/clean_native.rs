// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::fs::{flock, FlockOperation};
use tidefs_canonical_frame::fs_graph::{
    clean_writer::{CleanWriter, ExclusiveMember, OpenError, Scratch},
    GraphError, Request, Workspace, VOLUME_SECTORS,
};

type Sector = [u8; FRAME_BYTES];
struct Port {
    file: File,
    held: bool,
    fail_primary: bool,
}
impl ExclusiveMember for Port {
    fn held(&self) -> bool {
        self.held
    }
    fn read(&mut self, off: u64, out: &mut Sector) -> Result<(), GraphError> {
        self.file
            .read_exact_at(out, off)
            .map_err(|_| GraphError::Io)
    }
    fn put(&mut self, off: u64, data: &Sector) -> Result<(), GraphError> {
        if self.fail_primary && off < LABEL_AREA_BYTES {
            return Err(GraphError::Io);
        }
        self.file
            .write_all_at(data, off)
            .map_err(|_| GraphError::Io)
    }
    fn sync(&mut self) -> Result<(), GraphError> {
        self.file.sync_all().map_err(|_| GraphError::Io)
    }
}
fn hash(data: &[u8]) -> [u8; 32] {
    *blake3::hash(data).as_bytes()
}
fn acquire(path: &Path, tip: [u8; 32], fail_primary: bool) -> Result<CleanWriter<Port>, OpenError> {
    let file = raw(path);
    let bytes = file.metadata().unwrap().len();
    let held = flock(&file, FlockOperation::NonBlockingLockExclusive).is_ok();
    CleanWriter::acquire(
        Port {
            file,
            held,
            fail_primary,
        },
        bytes,
        Request {
            identity: ID,
            dataset: V,
            root_digest: tip,
        },
        Scratch {
            graph: Workspace {
                sectors: &mut [[0; FRAME_BYTES]; 3],
                marks: &mut [None; 128],
            },
            map: &mut [[0; FRAME_BYTES]; VOLUME_SECTORS],
        },
        hash,
    )
}

#[test]
fn clean_native_writer_retains_custody_and_reopens_same_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let alias = dir.path().join("alias");
    let mut p = LocalPool::create_new(&path, ID, size(96)).unwrap();
    p.create_volume(V, 4 * B).unwrap();
    let stamp = p.write_volume(V, B, &[0x35; FRAME_BYTES]).unwrap();
    fs::hard_link(&path, &alias).unwrap();
    assert!(matches!(
        acquire(&alias, stamp.digest, false),
        Err(OpenError::NotExclusive)
    ));
    drop(p);
    assert!(matches!(
        acquire(&path, [0; 32], false),
        Err(OpenError::Graph(GraphError::StaleRoot))
    ));
    let mut writer = acquire(&alias, stamp.digest, false).unwrap();
    assert_ne!(writer.digest(), stamp.digest);
    assert_eq!(writer.capacity(), 4 * B);
    assert!(matches!(
        LocalPool::import(&path, ID, 0),
        Err(Error::MemberBusy)
    ));
    let mut out = [0; FRAME_BYTES];
    writer
        .read(B, &mut out, &mut [0; FRAME_BYTES], hash)
        .unwrap();
    assert_eq!(out, [0x35; FRAME_BYTES]);
    writer
        .read(2 * B, &mut out, &mut [0; FRAME_BYTES], hash)
        .unwrap();
    assert_eq!(out, [0; FRAME_BYTES]);
    let mut write = |offset, data: &Sector| {
        writer.write_sector(
            offset,
            data,
            Scratch {
                graph: Workspace {
                    sectors: &mut [[0; FRAME_BYTES]; 3],
                    marks: &mut [None; 128],
                },
                map: &mut [[0; FRAME_BYTES]; VOLUME_SECTORS],
            },
            &mut [0; FRAME_BYTES],
            hash,
        )
    };
    write(2 * B, &[0xa7; FRAME_BYTES]).unwrap();
    write(3 * B, &[0x59; FRAME_BYTES]).unwrap(); // final short canonical chunk
    writer.flush(None, hash).unwrap();
    writer
        .read(2 * B, &mut out, &mut [0; FRAME_BYTES], hash)
        .unwrap();
    assert_eq!(out, [0xa7; FRAME_BYTES]);
    let published = writer.digest();
    drop(writer);
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(stamp.generation.get() + 1).unwrap();
    assert_eq!(view.stamp().digest, published);
    assert_eq!(
        view.read_volume(V, B, FRAME_BYTES).unwrap(),
        [0x35; FRAME_BYTES]
    );
    assert_eq!(
        view.read_volume(V, 0, FRAME_BYTES).unwrap(),
        [0; FRAME_BYTES]
    );
    assert_eq!(
        view.read_volume(V, 2 * B, FRAME_BYTES).unwrap(),
        [0xa7; FRAME_BYTES]
    );
    assert_eq!(
        view.read_volume(V, 3 * B, FRAME_BYTES).unwrap(),
        [0x59; FRAME_BYTES]
    );
}

#[test]
fn clean_native_writer_refuses_abandoned_bytes_and_unconfirmed_publication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let bytes = size(96);
    let mut p = LocalPool::create_new(&path, ID, bytes).unwrap();
    let stamp = p.create_volume(V, B).unwrap();
    drop(p);
    let f = raw(&path);
    let off = bytes - LABEL_AREA_BYTES - B;
    f.write_all_at(&[0x35], off + 13).unwrap();
    f.sync_all().unwrap();
    assert!(matches!(
        acquire(&path, stamp.digest, false),
        Err(OpenError::NotClean)
    ));
    let old = MemberReader::open(&path, ID)
        .unwrap()
        .recover_root(0)
        .unwrap()
        .stamp;
    assert_eq!(old, stamp);
    assert_eq!(sector(&f, off)[13], 0x35);
    f.write_all_at(&[0], off + 13).unwrap();
    f.sync_all().unwrap();
    assert!(matches!(
        acquire(&path, stamp.digest, true),
        Err(OpenError::Unconfirmed { backup: false, .. })
    ));
    let reopened = MemberReader::open(&path, ID)
        .unwrap()
        .recover_root(0)
        .unwrap()
        .stamp;
    assert_eq!(reopened.generation.get(), stamp.generation.get() + 1);
    assert!(matches!(
        acquire(&path, reopened.digest, false),
        Err(OpenError::NotClean)
    ));
    let p = LocalPool::import(&path, ID, reopened.generation.get()).unwrap();
    assert_eq!(
        p.view().unwrap().read_volume(V, 0, FRAME_BYTES).unwrap(),
        [0; FRAME_BYTES]
    );
}
