# Mounted two-member volume READ regression

Use a disposable Linux guest with ublk,
a private TideFS runtime and one production host I/O provider. Create a fresh
`replicated=2` Pool on two regular files. Import it writable as a FUSE mount
and attach a fresh **named** volume to that mounted owner, not a standalone
block export. Use an ordinary 4 KiB block geometry with no transforms or
auxiliary pack. Do not mount a filesystem on the exported block device or
run other readers during counter assertions.

Each invocation takes `STAGE TIDEFSCTL POOL MOUNT UBLK_DEVICE PROVIDER_PID`.
Use `mirror-volume-read.py` as follows:

1. `seed` reads two unmapped blocks, writes the first, reads both again
   before sync, then syncs. Each `O_DIRECT` read must return the exact
   bytes with one resident READ and no member READ. The following
   block remains an unmapped hole. Detach/export normally, then reimport
   and reattach before testing. Keep the provider identity accurate.
2. `read` opens ublk with `O_DIRECT`, requires exact data plus zeros, and
   requires physical member READ terminals with no WINDOW terminals on
   the same live provider. Repeat after detaching and reattaching.
3. `damage-peer ... --disposable-peer MEMBER2.img` locates the unique
   seeded body in the second **test-only raw file** and flips one byte
   while the mounted owner is live. It requires `EIO` and physical hosted
   READ terminals, not a valid single-copy response. It restores the byte
   before checking that the same device can return the exact block again.
   Never pass an actual storage member or run against an active service.

For gated fault coverage, hold the provider's actual member transfer in
both map and payload phases. A prior selecting barrier that hides either
member's evidence must reject a fresh capture/rejoin as busy, not supply
new evidence from the other member. Complete the map normally, then park
such a barrier before payload capture to check that no map lease remains.
An indeterminate READ may keep the outstanding member generation charged
until reopen; a terminal member error releases both stage leases and
returns no bytes. The counter/byte fixture above does not simulate provider
loss or prove pin release timing; the model records those boundaries.
