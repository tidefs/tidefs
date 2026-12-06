// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", target_endian = "little"))]
use std::{
    fs, io,
    num::NonZeroU64,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tidefs_guest_block::serve_writable_with_file_port;
use tidefs_local_member::{
    CompletionRecord, DatasetId, Error, FileJoinPort, JoinEdge, JoinRegistration, LocalPool,
    MemberIdentity, ReceiptOffer, RootStamp, LABEL_AREA_BYTES,
};

// Refuse before any data transfer. The port observes a real socket name, not a
// flag supplied by the backend, so this also tests when the reservation occurs.
struct RefusingPort {
    socket: PathBuf,
    arms: Arc<AtomicUsize>,
}
impl FileJoinPort for RefusingPort {
    fn arm(&mut self, _: NonZeroU64) -> io::Result<()> {
        assert!(fs::symlink_metadata(&self.socket)?.file_type().is_socket());
        self.arms.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::other("injected port refusal"))
    }
    fn write_word(&mut self, _: NonZeroU64, _: u16, _: u32) -> io::Result<()> {
        unreachable!()
    }
    fn read_word(&mut self, _: NonZeroU64, _: u16) -> io::Result<u32> {
        unreachable!()
    }
    fn start(&mut self, _: &JoinRegistration) -> io::Result<JoinEdge> {
        unreachable!()
    }
    fn receipt(&mut self, _: ReceiptOffer) -> io::Result<(JoinEdge, bool)> {
        unreachable!()
    }
    fn run(
        &mut self,
        _: &mut dyn FnMut(u128, u64) -> Result<[u8; 32], Error>,
    ) -> Result<(), Error> {
        unreachable!()
    }
    fn take(&mut self, _: NonZeroU64, _: u64) -> io::Result<(JoinEdge, CompletionRecord)> {
        unreachable!()
    }
}
#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn clocked_writer_checks_exact_root_before_binding_and_arms_before_repair() {
    let t = tempfile::tempdir().unwrap();
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = t.path().join("member");
    let socket = t.path().join("export.sock");
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let volume = DatasetId([4; 16]);
    let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 20 * 4096).unwrap();
    let tip = pool.create_volume(volume, 8192).unwrap();
    drop(pool);
    let mut damaged = fs::read(&path).unwrap();
    let slot = (1 + tip.generation.get() as usize % 2) * 4096;
    damaged[slot..slot + 4096].fill(0);
    fs::write(&path, &damaged).unwrap();
    let arms = Arc::new(AtomicUsize::new(0));
    let attempt = |root| {
        let error = serve_writable_with_file_port(
            &socket,
            &path,
            id,
            volume,
            root,
            Box::new(RefusingPort {
                socket: socket.clone(),
                arms: arms.clone(),
            }),
        )
        .unwrap_err();
        assert!(
            fs::read(&path).unwrap() == damaged,
            "refusal changed the member"
        );
        error
    };
    let occupied = UnixListener::bind(&socket).unwrap();
    let mut wrong_digest = tip;
    wrong_digest.digest[0] ^= 1;
    for wrong in [
        RootStamp {
            generation: NonZeroU64::MIN,
            ..tip
        },
        wrong_digest,
    ] {
        let error = attempt(wrong);
        assert!(
            matches!(
                error.get_ref().and_then(|e| e.downcast_ref::<Error>()),
                Some(Error::RootStampMismatch)
            ),
            "{error}"
        );
    }
    assert_eq!(attempt(tip).kind(), io::ErrorKind::AddrInUse);
    assert_eq!(arms.load(Ordering::SeqCst), 0);
    let _peer = UnixStream::connect(&socket).unwrap();
    occupied.accept().unwrap();
    drop(occupied);
    fs::remove_file(&socket).unwrap();
    assert_eq!(attempt(tip).to_string(), "injected port refusal");
    assert_eq!(arms.load(Ordering::SeqCst), 1);
    assert!(!socket.exists());
}
