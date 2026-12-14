# Remote snapshot send confirmation

Run this check on an isolated Linux guest with FUSE, `/dev/full`, and permission
to mount and unmount test filesystems. Build `tidefsctl` with `block-volume`,
`cluster`, and `remote-snapshot`. Use `tidefs-storage-node` from the same
revision. `cluster` supplies the credential provisioning command; the
receiver does not need to start a cluster lease.

```sh
python3 validation/remote-snapshot-receipt/run.py \
  /path/to/tidefsctl /path/to/tidefs-storage-node /path/to/new-artifact-directory
```

The test uses loopback, disposable transport credentials, and different root
authentication keys at the source and receiver. It verifies refusal without
publication when the receiver is unprovisioned or either endpoint presents
the wrong key for the same node ID. With matching peer credentials, it sends
a VFSSEND2 stream and reopens the received filesystem with the receiver's
root key to verify exact file contents. It checks both `snapshot send` and
`tidefs-storage-node client ... receive --file`. The storage-node client no
longer takes a root key for `receive`: set the key at the receiver and pass
the two transport credential flags before the `receive` subcommand.

To launch from JSON, run `tidefs-storage-node server --config PATH` without
other server flags. If you previously passed `--node-id` or `--bind` alongside
`--config`, remove those flags and set `node_id` and `bind` in the file.
Set `transport_node_credential` to
the receiver's private credential path and `transport_trusted_peer_identities`
to a nonempty array of trusted sender public identity paths. Use absolute paths
or paths relative to the daemon's working directory. Omit both fields to start
without snapshot trust. The daemon rejects an incomplete pair instead of
starting without trust. The test checks both launch modes.

Receives into the same local parent directory share a nonblocking lock.
The test holds that lock from a separate process and checks that both remote
receive protocols refuse without changing existing staging. Once the lock
is released, the receiver accepts the transfer and reopens the exact data.
Use separate parent directories for independent destinations that need to
receive in parallel.

A retry opens a checkpoint only if the staging entry is a directory. The
loopback test checks that a staging symlink and a regular file are refused
without changing either entry or the directory named by the symlink. Keep
the destination parent under the receiver's control while receiving.

A full receive needs a new destination name. Both remote protocols refuse a
dangling symlink before creating staging. Publication also refuses an entry
created after the initial check. The local publication test covers an empty
directory that appears just before the rename.

The test uses `cc` to build a fault injector for the receiver's final
directory sync. If the rename succeeds but the sync fails, both clients
report that publication occurred but its durability is unconfirmed. The
test reopens the exact data and checks that neither client reports success.

With stdout redirected to `/dev/full`, the storage-node receive client must
exit 1 and print the complete receipt on stderr. The receiver must still reopen
with the exact data. Under the same condition, the snapshot sender
must exit 1, report the receiver's acknowledgement on stderr, and still write
the requested local copy. If the local file already exists, the sender must
leave it unchanged and also report the copy error. The source member must be
unchanged in all cases. This test does not qualify other transport carriers,
credential rotation, or recovery from an interrupted transfer.
