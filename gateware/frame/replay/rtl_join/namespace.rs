// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_local_member::{AttachedNamespace, RenameMode};

pub(super) fn rename_recovery(
    sim: &std::ffi::OsStr,
    id: MemberIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let fs = DatasetId([7; 16]);
    let volume = DatasetId([8; 16]);
    let mut pool =
        LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 80 * FRAME_BYTES as u64)?;
    pool.create_volume(volume, 4096)?;
    pool.create_filesystem(fs)?;
    let source = pool.create_file(fs, b"from", b"source")?.generation;
    let displaced = pool.create_file(fs, b"to", b"displaced")?.generation;
    let tip = pool.create_file(fs, b"peer", b"other")?;
    let peer = tip.generation;
    drop(pool);

    // Both the root and dataset kind come from the supervisor, never a request
    // from the port. Refusal must not take ownership or repair the member.
    let image = std::fs::read(&path)?;
    let mut wrong = tip;
    wrong.digest[0] ^= 1;
    for (dataset, root) in [(fs, wrong), (volume, tip)] {
        let (port, probe) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
        let result =
            AttachedNamespace::writable_exact_with_file_port(&path, id, dataset, root, port);
        if dataset == fs {
            assert!(matches!(result, Err(Error::RootStampMismatch)));
        } else {
            assert!(matches!(result, Err(Error::ExpectedFilesystem)));
        }
        assert!(probe.lock().unwrap().owner.is_none());
        assert!(
            std::fs::read(&path)? == image,
            "refused namespace attachment mutated its member"
        );
    }
    // A valid digest is not an exact stamp when its generation is wrong.
    let (port, probe) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
    let wrong_generation = RootStamp {
        generation: displaced,
        ..tip
    };
    let inconsistent =
        AttachedNamespace::writable_exact_with_file_port(&path, id, fs, wrong_generation, port);
    assert!(
        matches!(inconsistent, Err(Error::RootStampMismatch)),
        "wrong generation paired with correct digest admitted"
    );
    assert!(probe.lock().unwrap().owner.is_none());
    assert!(
        std::fs::read(&path)? == image,
        "stamp refusal mutated its member"
    );
    let (port, probe) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
    let mut ns = AttachedNamespace::writable_exact_with_file_port(&path, id, fs, tip, port)?;
    assert_eq!(ns.lookup(b"from")?, source);
    assert_eq!(ns.lookup(b"to")?, displaced);
    let ownership = ns.barrier(None)?;
    assert_eq!(ownership.generation, tip.generation.checked_add(1).unwrap());
    assert_eq!(
        probe.lock().unwrap().starts,
        0,
        "clean import rewrote a frame"
    );
    assert!(matches!(
        ns.rename(b"from", b"to", RenameMode::NoReplace),
        Err(Error::NameExists)
    ));
    assert_eq!(ns.barrier(None)?, ownership);
    assert_eq!(probe.lock().unwrap().starts, 0);

    ns.rename(b"from", b"to", RenameMode::Replace)?;
    assert_eq!(ns.lookup(b"to")?, source);
    assert!(matches!(ns.lookup(b"from"), Err(Error::NameNotFound)));
    assert_eq!(ns.info(displaced)?, (9, 0));
    assert_eq!(ns.read(displaced, 0, 9)?, b"displaced");
    assert!(matches!(
        ns.write(displaced, 0, b"!"),
        Err(Error::DetachedWrite)
    ));
    ns.write(source, 0, b"SOURCE")?;
    let committed = ns.barrier(Some(source))?;
    assert_eq!(ns.barrier(None)?, committed);
    assert!(probe.lock().unwrap().starts > 0);

    // Lose the post-take producer read for the catalog. The new directory
    // and filesystem root are already stored, but are not yet authoritative.
    {
        let mut f = probe.lock().unwrap();
        f.target = Some(PoolTree::Catalog);
        f.armed = true;
    }
    let result = ns.rename(b"to", b"peer", RenameMode::Exchange);
    assert!(matches!(result,Err(Error::Io(e)) if e.kind()==io::ErrorKind::TimedOut));
    assert!(probe.lock().unwrap().injected);
    assert!(matches!(ns.barrier(None), Err(Error::WriterFenced)));
    assert!(matches!(ns.lookup(b"to"), Err(Error::WriterFenced)));
    drop(ns);

    let mut ro = AttachedNamespace::read_only(&path, id, fs, 0)?;
    assert_eq!(ro.barrier(None)?, committed);
    assert_eq!(
        ro.entries()?,
        [(b"peer".to_vec(), peer), (b"to".to_vec(), source)]
    );
    assert_eq!(ro.read(source, 0, 10)?, b"SOURCE");
    assert_eq!(ro.read(peer, 0, 10)?, b"other");
    assert!(matches!(ro.info(displaced), Err(Error::NameNotFound)));
    drop(ro);
    let (port, _) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
    let mut recovered =
        AttachedNamespace::writable_exact_with_file_port(&path, id, fs, committed, port)?;
    recovered.rename(b"to", b"peer", RenameMode::Exchange)?;
    let final_tip = recovered.barrier(None)?;
    drop(recovered);
    let mut ro = AttachedNamespace::read_only(&path, id, fs, final_tip.generation.get())?;
    assert_eq!(ro.barrier(None)?, final_tip);
    assert_eq!(ro.lookup(b"peer")?, source);
    assert_eq!(ro.lookup(b"to")?, peer);
    assert_eq!(ro.read(source, 0, 10)?, b"SOURCE");
    assert_eq!(ro.read(peer, 0, 10)?, b"other");
    println!("Clocked namespace kept the displaced inode pinned and reopened the last acknowledged rename");
    Ok(())
}
