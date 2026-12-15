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

`SIGTERM` and `SIGINT` can stop an attached writer, but are not a safe
substitute for ordinary unmount when the mount path has moved or been
reused. The holder's cleanup can detach a different mount at the old
pathname. Lazy unmount can leave the old connection active, and a failed
forced unmount can disconnect it while leaving the mount attached. If the
path has already moved or been reused, inspect the mount table in the
holder's mount namespace. Do not unmount the old pathname on the
assumption that it still names the clustered mount. See the
[Linux teardown tests](../validation/clustered-filesystem/README.md#rename-the-parent-of-an-attached-mount-before-stopping).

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
