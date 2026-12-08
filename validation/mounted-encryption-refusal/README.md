# Encrypted filesystem mount refusal

Run this fixture on a disposable Linux FUSE guest. It creates private file
members and uses a separate runtime directory. It does not enable mounted
crypto or test offline encrypted data handling.

```sh
sudo unshare --mount --propagation private bash -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
  exec bash validation/mounted-encryption-refusal/run.sh "$1" /var/tmp
' bash /absolute/path/to/tidefsctl
```

The fixture checks read/write and read-only requests against the same
exported encrypted member, with and without its sealed key envelope. Each
request must fail without a mount, an import record, or any change to the
member's bytes. An unencrypted control mounts, serves a file, and exports.
