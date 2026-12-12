# Mounted detached file allocation trial

This experimental format is for fresh, disposable regular-file media only.
On an isolated Linux test host with `/dev/fuse`, build from this branch:

```sh
cargo build --locked --release -p tidefsctl --features root-bound-allocation-trial
```

Run `mounted-detached-file-allocation.py` with the resulting binary and an
empty scratch directory. Run it as root inside a private mount namespace,
with an empty tmpfs at `/run/tidefs` and scratch-local `HOME`,
`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_CACHE_HOME`. The runner creates
its own member file and unique Pool name. Do not run it against live Pools.

The Linux run at `dcb04ebc9` wrote an ordinary 128 KiB FUSE file and synced
it. A snapshot kept offset 129622016 at birth 7 through export and remount,
and a sibling was allocated at 129757184. After the snapshot was destroyed,
a new write reused 129622016 at birth 4114. Both files returned exact bytes
after the final clean remount. The filesystem-engine test also checked
that each `sync_inode` advanced the canonical Pool generation once.

This is not a format or performance qualification. The run did not cut the
mounted owner at the selector, hold an independent reader across release,
exercise a full scrub, or test host-wide foreground capacity.
