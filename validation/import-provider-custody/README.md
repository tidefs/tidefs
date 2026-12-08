# Local Pool import custody after owner loss

Run with a release `tidefsctl` on a disposable Linux host with FUSE and
Python 3.11 or later. Give each run its own mount namespace and empty
TideFS runtime directory:

```sh
sudo timeout -k 5s 110s unshare --mount --propagation private bash -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
  exec python3 "$@"
' bash validation/import-provider-custody/run.py /path/to/tidefsctl
```

The fixture syncs a file and directory on an ordinary mounted Pool, then
kills the owner while a separate open description retains a shared lock
on the exact import record. Writable and read-only mounts must refuse
without replacing the record or changing any bytes on the member. Closing
the last duplicate must allow reimport, exact file readback, and clean
export. On an unfenced control, `--unfenced-control` instead requires a
successful read-only mount while the old lock is held, and verifies that
the import record was replaced.

This exercises the actual import transition with the same Linux lock
semantics used for a provider's open file description. It does not submit
member I/O to an executor, model device power loss, or establish that a
particular backend correctly signals terminal I/O.
