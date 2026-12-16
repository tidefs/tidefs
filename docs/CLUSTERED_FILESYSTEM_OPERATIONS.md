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

Without `--stopped-fuse`, this command can only replay a saved drain and
refresh an authenticated recall for the same grant. It cannot start recall,
acquire a grant, or mount. See the
[drained return tests](../validation/clustered-filesystem/README.md#recover-a-drained-filesystem-writer-return).

## Recover a stopped Linux FUSE writer without a drain checkpoint

On the original Linux node, with the original private holder state and
credentials, add `--stopped-fuse` to the exact-grant command above. Linux
FUSE saves its recovery record before asking for a writer grant, so this
also works if the process died without receiving the grant reply. Get the
grant serial from `filesystem-status`; match both the holder and incarnation.
An absent row or a timed-out status request does not prove that a request
failed or that a grant returned. A queued ticket is not a grant. Recovery
refuses a live holder, an invalid record, or a grant for another holder or
filesystem. Older Linux FUSE writers recorded custody only after receiving
a grant; their existing records still work. Do not copy, replace, or roll
back the holder directory, or reuse the credentials and incarnation on
another node. Do not use shared or replicated storage for this directory.
There is no equivalent recovery from a local process lock for a guest,
card, or kernel attachment.

Recovery commits recall before returning the grant. Earlier committed
edits remain in the filesystem; a command ordered after recall cannot
change it. Recovery does not resend unknown edits or turn an earlier
`EIO` into a successful write. Exit `0` reports the exact release index;
exit `2` means unconfirmed, so preserve the state and retry after quorum
returns. Exit `1` reports a local error. This command never unmounts a
path. Inspect and remove any disconnected mount separately, at its
verified location.

## Recover a killed Linux FUSE waiter

If a Linux FUSE mount started with `--handoff-timeout` died while waiting,
run `tidefsctl cluster filesystem-recover-handoff` on the original node
with the same pool, dataset, root, holder ID and incarnation, voter
service flags, private `--state-dir`, certificate, and key. Omit the
mountpoint and `--handoff-timeout`. No ticket number is needed, even if
the holder died before it received the ticket. This requires a waiter
started by a version that records its queue attempt before contacting
quorum. Do not copy or roll back its state.

| Exit | What you know |
| --- | --- |
| `0` | Quorum confirmed withdrawal of the original queue attempt. That attempt cannot later activate. A recall already requested from its predecessor stays in effect. |
| `2` | Withdrawal is unconfirmed. Restore quorum and retry with the same state. If the command reports an issued grant serial, use `filesystem-recover-return --stopped-fuse --grant SERIAL` instead. |
| `1` | The state is invalid or still locked by a live process, or there was a local error. If reporting failed, retry with working stdout and the original state. |

The command never mounts, installs an offer, or returns any grant. A
successor must still acquire its own grant after existing grants return.
