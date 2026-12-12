# Ordinary native VFS root admission

Run this fixture with a packaged TideFS CLI, Linux 7.0 kernel with built-in
FUSE, the matching TideFS VFS module, and a static BusyBox:

```sh
python3 validation/ordinary-native-vfs/run.py "$PWD" "$cli" "$kernel" \
  "$vfs" "$busybox" "$scratch" "$evidence"
```

Use new, empty scratch and evidence directories on a QA host with KVM,
`cc` with static linking, `cpio`, and `gzip`. The fixture creates a
96 MiB disposable member and boots guests without a network device.
The guest disallows writes to held block devices so the test can check
exclusive custody.

The first boot uses FUSE to create and export a named filesystem and a
block volume. The next boot uses native `fsopen`: it rejects missing,
text, unsealed, and wrong keys, a writable mount request, a live writer,
an absent name, and a volume name. With the correct sealed key, it
mounts the filesystem read-only, checks the directory entries and file
metadata, and reads the full file and a nonzero-offset range. The mount
refuses writes and a writable remount, and keeps out a raw writer even
after the mount input descriptors close. Unmount leaves the member
unchanged.

Six more boots each damage one selected dependency: the superblock,
manifest, inode, directory, file layout, or content chunk. Each must
refuse the mount without changing the damaged image. The fixture restores
the bytes between boots. The final boot reopens the original member through
FUSE and checks the same file bytes and modes.

This fixture covers small uncompressed content and an inline manifest
and directories on one member. It does not qualify indexed directories,
sparse readback, native writes, performance, or physical power loss.
