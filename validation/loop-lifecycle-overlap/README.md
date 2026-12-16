# Overlapping Linux loop members during replacement and rebuild

Run this test only on an authorized Linux QA host with permission to allocate
loop devices and mount FUSE. It needs Python 3.11 or later, `losetup`,
`blockdev`, `udevadm`, `findmnt`, `fusermount3`, a C compiler, and about 2 GiB
of scratch space. Pass the installed `tidefsctl` and an empty directory you
own with mode `0700`. Do not pass real devices.

```sh
python3 -I validation/loop-lifecycle-overlap/run.py "$CLI" "$SCRATCH"
```

The test uses `pool import --foreground --mountpoint` for the owner and
opens a fresh owner for each cold read. It checks every disposable loop mapping against the
kernel's backing inode, offset, and capacity. The overlapping candidate's
trailing label starts at the retained member's primary label even though the
candidate's Store data range is blank. Mounted replacement must refuse overlap
with either the predecessor or survivor. Rebuild under a read-only,
rebuild-only FUSE owner must refuse overlap with its survivor. The test
takes two identical whole-image scans before each refusal check, with a
600 ms pause between scans so they cannot both fit within the mounted
reclaim service's 500 ms interval. It compares the first scan after the
reply. The pause does not guarantee that the owner is idle: the test leaves
maintenance running and does not retry the command or a changed postimage.
It also checks the same roster, no replacement evidence, and the
exact acknowledged bytes live and on a fresh read-only mount.
Adjacent mappings must still support replacement and rebuild, with the exact
successor roster and payload. The adjacent replacement must refuse with the
root unmounted, read-only, or covered by a different kernel mount. It then
mounts a child filesystem and syncs independent guard bytes. The live owner
must refuse without changing either image, the roster, or either file. The
same request must succeed through that same owner after unmounting only the
child. These unmounts may retry for up to three seconds after a structured
`owner_busy` refusal, which precedes detach. Each refusal must leave the
same kernel mount ID in place. Any other error fails the row. Run with `--with-ublk` and a Linux ublk control device to also verify
refusal while a named volume is attached, successful replacement after
acknowledged detach, and exact block data on a cold reopen.

The recovery case kills the FUSE owner after it records the replacement
identity but before it writes to the candidate. A retry at the same locator with an overlapping mapping must leave the images
and evidence unchanged. Restoring the disjoint mapping must allow the
original replacement identity to complete. The test detaches its loops and
leaves the backing images in scratch for diagnosis.

Exit zero with `LOOP-LIFECYCLE-OVERLAP-PASS` is the acceptance result. To
diagnose one row without requiring the others to pass, add `--case NAME`;
`--help` lists the names. A passing row does not certify the full gate,
independent failure domains, arbitrary stacked block mappings, or concurrent
privileged reconfiguration of the backing media.
