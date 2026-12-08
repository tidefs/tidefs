# Mounted parity worker validation

Run this fixture as root in a disposable Linux guest with `/dev/fuse`,
`findmnt`, Python 3, and a release `tidefsctl` built with
`tidefs-local-object-store/distributed-repair`. It creates four private
sparse image files and an ordinary 3+1 erasure Pool. It never uses an
existing Pool.

```sh
python3 validation/mounted-parity-workers/run.py /path/to/tidefsctl workers --damage
```

The fixture checks that a durable 8 MiB write starts the parity workers,
then exports and reopens read-only. Cold direct reads compare every byte
without starting a parity worker. The damage check changes one raw shard
byte and expects the ordinary strict read to return `EIO`. It restores the
byte and verifies the file. This is not a degraded mount or repair test;
the `tidefs-erasure-coding` unit tests cover reconstruction below that gate.

For paired timing, pass `serial` with the unmodified reference binary and
`workers` with the candidate. Alternate builds on the same guest. Compare
write plus both syncs and the cold reads separately.

To check live worker settings and reopen behavior, run the five-member
3+2 case:

```sh
python3 validation/mounted-parity-workers/run.py /path/to/tidefsctl limits
```

This case needs three CPUs available to the owner. It observes growth
from two to three workers, retirement after a live limit reduction,
inline writes after reopening with the saved zero limit, and a
mount-local two-worker cap. A read-only reopen verifies all five files.
