# Interrupted offline Pool destroy

On a disposable Linux guest with `/dev/fuse`, a private `/run/tidefs`, and
`TMPDIR` on a filesystem that admits TideFS file members, run:

```sh
cc -Wall -Wextra -Werror -fPIC -shared validation/pool-destroy-recovery/hold.c -o /tmp/destroy-cut.so -ldl
python3 -I validation/pool-destroy-recovery/run.py /path/to/installed/tidefsctl /tmp/destroy-cut.so
```

The fixture kills only its own destroy command, after the second member's real
trailing-label `fsync`. Both primary labels must still say exported. Imports
must refuse using only media evidence, with unchanged hashes. Wrong UUID or
partial roster cannot finish the operation. Exact confirmation on both members
completes both families (optionally zeroing them) without changing their data
regions. This is a process cut before primary writes, not physical power loss
or a cut during label zeroing.
