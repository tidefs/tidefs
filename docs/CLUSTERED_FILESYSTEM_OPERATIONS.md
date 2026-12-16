# Stop and recover a native clustered FUSE writer

Use ordinary `umount` for a planned stop. Verify Linux mount removal and
the quorum-confirmed grant return separately. This guide applies to Linux
`tidefsctl cluster filesystem-mount`, not local FUSE or the virtiofs guest
carrier.

## Stop a mounted writer

1. Stop applications using the mount. Sync and close their files, and
   check for errors. Do not ignore a write or sync error just because the
   file closed.
2. Keep the mountpoint and its parent directories in place. Run ordinary
   `umount` on the mountpoint. If it reports `EBUSY`, close the remaining
   references and retry. Do not use lazy or forced unmount as a shortcut.
3. Wait for `filesystem-mount` to exit. Confirm in the mount namespace
   where you attached it that the intended mount is gone before reusing
   its path. Exit `0` from the holder confirms grant return, but does not
   prove that the correct mount detached.
   A mount error can also report that the grant returned at a specific
   committed index. If return is unconfirmed, preserve the original
   holder's state and credentials.

`SIGTERM` and `SIGINT` stop the writer and close its FUSE channel. They
do not unmount by pathname. The original mount can remain attached but
disconnected, including at a moved location. Inspect the mount table in
the holder's mount namespace, identify the disconnected mount, and use
ordinary `umount` on its verified location. Do not assume the original
pathname still names that mount.

After ordinary unmount or a stop signal, a live holder with a pending
edit makes one bounded attempt to confirm that exact edit. It can return
the grant if quorum confirms success or a definitive refusal. Shutdown
cannot change the error already reported to the original caller. If the
decision is still unconfirmed, the holder does not return the grant.

If the mount helper reports a missing device descriptor, check the mount
table in the same namespace before retrying or reusing the path. In the
[lost helper channel test](../validation/clustered-filesystem/README.md#lose-the-device-after-helper-attachment),
the helper had already attached the mount. Lookups failed with `ENOTCONN`,
but the mount was still present after the grant returned. If you confirm
that the intended disconnected mount is still at its unchanged path, use
ordinary `umount` and verify removal separately from grant return.

## Inspect clustered filesystem reservations

Run `tidefsctl cluster filesystem-status` with the pool and dataset IDs,
provisioned root, holder ID and incarnation, credentials, and voter service
flags from the mount command. Use an enrolled writer's certificate and
key. Omit the mountpoint, `--state-dir`, and `--handoff-timeout`; add
`--json` for machine-readable output. Use CLI and voter binaries from the
same build.

| Exit | What you know |
| --- | --- |
| `0` | Quorum confirmed the reservation list at the reported applied index. An empty list means no committed grants at that index. |
| `2` | Quorum could not confirm a view. This is not an empty list. |
| `1` | The command hit a local error, including failure to write its report. |

Status neither takes a grant nor proves that the original holder stopped,
that its mount detached, or that its exact return committed. A successor
must still obtain its own grant.

## Recover a drained filesystem writer return

If the original holder stopped with a drain checkpoint but did not confirm
the return, run `tidefsctl cluster filesystem-recover-return --grant SERIAL`
locally with the same pool, dataset, root, holder, and voter service flags
as the mount command. Omit the mountpoint and `--handoff-timeout`. Use the
original holder's private, absolute `--state-dir`, certificate, and key.
Use the exact grant serial from the original holder's diagnostic or the
quorum-confirmed blocking reservation for that holder and incarnation.
Do not delete or recreate the state, or copy it to a different holder.

| Exit | What to do |
| --- | --- |
| `0` | Record the confirmed return index. |
| `2` | The return is unconfirmed. Keep the checkpoint and retry with the same inputs after restoring quorum. |
| `1` | Check the local error. If stdout could not deliver a confirmed receipt, retry with working stdout and the same checkpoint. |

This command can replay a saved return and record a newer authenticated
recall for the same grant. It cannot resolve a pending edit, start recall,
acquire a grant, or mount. If there is no valid checkpoint, do not infer
a return from a missing mount or dead process. An unresolved edit can
leave the grant outstanding and block successors after all voters
restart. Preserve the holder state and voter journals. See the
[recovery tests](../validation/clustered-filesystem/README.md#recover-a-drained-filesystem-writer-return).
