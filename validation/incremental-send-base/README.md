# Incremental snapshot send from a retained base

On a disposable Linux FUSE guest, run as root with the installed default
`tidefsctl` and a private `/run/tidefs`. The test creates a regular-file
member and writes a fresh root authentication key into the process environment.
Only use a new artifact directory.

```sh
bash validation/incremental-send-base/run.sh /path/to/tidefsctl /path/to/artifacts
```

The fixture takes the base identity from an actual full VFSSEND1 stream,
retains the root with a snapshot, and syncs new file contents through FUSE.
The installed sender must use the exact retained base for live VFSSEND1
and VFSSEND2 and offline VFSSEND1. It must refuse mismatched, malformed,
and destroyed base identities without creating an output file. A fresh
read-only mount must still see the updated contents. Pass `baseline` as the
third argument to reproduce the pre-fix live sender refusal. This tests the
sender, not stream receive, media loss, or remote transport.
