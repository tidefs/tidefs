# Ordinary native VFS root admission

Run this fixture with a packaged TideFS CLI, Linux 7.0 kernel with built-in
FUSE, the matching TideFS VFS module, and a static BusyBox:

```sh
python3 validation/ordinary-native-vfs/run.py "$PWD" "$cli" "$kernel" \
  "$vfs" "$busybox" "$scratch" "$evidence"
```

Use a new empty scratch directory and an empty evidence directory. The script
The guest disables writes to held block devices as required for custody.
creates its own 96 MiB disposable image and passes it to a KVM guest without a
NIC. The FUSE boot creates and exports an ordinary named filesystem and a block
volume on that whole member. A fresh boot exercises native `fsopen` admission:
no key, text key, unsealed key, writable mount, live writer, absent name, wrong
kind, and wrong MAC must be refused. The correct key verifies the authenticated
superblock and transaction manifest but still cannot produce a mount. Releasing the context releases
custody; the test compares the full member before and after the probes. The last
boot reopens the same filesystem through FUSE and checks bytes and modes.

This is not a native namespace, performance, or physical power-cut test.
