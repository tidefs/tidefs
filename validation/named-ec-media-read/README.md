# Media read errors on a named erasure-coded ublk volume

Run in an isolated Linux guest as root with ublk, loop devices, a C compiler,
and Python 3. Use a private `/run/tidefs` for live owner records. The test
creates its own three sparse member images. Use an installed TideFS package
with ublk and erasure coding enabled.

```sh
python3 -I -u validation/named-ec-media-read/run.py /path/to/installed/bin/tidefsctl
```

The fixture syncs a 64 KiB direct write and stops the owner. After reattach,
it finds the two systematic shard bodies by unique byte witnesses and observes
`EIO` on positional reads of those exact member ranges. With one shard
unreadable, the whole request must match the bytes written. With both shards
unreadable, the request must return `EIO` without copying data to the caller.
After removing the fault, verify the live read and a clean reopen. This is
injected read failure, not a physical power cut or a repair test. The negative
control flag `--expect-refusal` requires one unreadable shard to surface as
`EINVAL` on the prior package.
