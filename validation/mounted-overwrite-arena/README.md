# Mounted overwrite arena qualification

Run `run.py` as root on the named disposable Linux host. Pass `--bin-dir`
with the candidate `tidefs-arena-host`, `tidefs-arena-seed` and
`tidefs-arena-mount` binaries, and `--disposable-host` with the exact guest
hostname. The runner creates fresh regular files, locks, sockets and
mountpoints under one temporary directory. It does not import an existing Pool.

The fixture mounts two Pool owner processes through the native FUSE session.
Both use one host READ service and one host WRITE service. It stops WRITE,
waits for the first owner to hold a pending worker socket, and checks that
reads on both mounts still return the expected bytes. The fixed-capacity
sequence uses page-aligned buffers and whole, aligned 128 KiB overwrites.
It checks the selected bytes after remount and the two seed grains that the
retained view protects.

This path stages an overwrite on WRITE and replies only after selection.
It does not qualify buffered writeback, arbitrary writes, snapshot mutation,
block-device provisioning, dispatcher progress during selector I/O, or the
matched OpenZFS gate. Its `tidefsd <poolname>` argument is supplied by the test
launcher. It does not install or supervise the services or add a new default
import path.
