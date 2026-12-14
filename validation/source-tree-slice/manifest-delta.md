# Sync one file and its parent on a loaded mount

The manifest key-range change reduced the time through file and directory
sync in all three pairs on a 32,768-file Linux 7.0 archive prefix. The
first control took longer even before `fsync`; the other two pairs took
9.85% and 13.10% less time with the change. This tests a fixed edit on a
loaded mount, not archive extraction or OpenZFS parity.

The writers were `tidefs/tidefs@7057add8` and the test commit
`220de300e` directly on that control. Each arm started with a separate
copy of the same clean, signed image. The carrier was one sparse 3 GiB
loop member on Linux 6.8/ext4 with the stock writable FUSE mount. The
archive prefix ended at the 32,768th regular file, retaining preceding
directories and symlinks. The seed extraction and sync were outside the
comparison.

Each arm changed one byte without growing the file, toggled the parent
mode's group-execute bit, restored the file's mtime, and synced the file
then its parent. The checker used a PID file descriptor to kill the actual
FUSE owner immediately after the final acknowledged `fsync`. The unchanged
control reader then mounted the image and verified all 34,582 paths, including
types, modes, sizes, mtimes, UID, GID, link counts, 239,782,833 file bytes,
and all eight symlink targets on both passes.

| Pair order | Edit through sync, control / change (ms) | File sync alone, control / change (ms) |
| --- | ---: | ---: |
| Control, change | 2066.201 / 724.209 | 1100.967 / 303.152 |
| Change, control | 774.370 / 698.096 | 379.544 / 306.020 |
| Control, change | 781.620 / 679.231 | 371.862 / 290.571 |

A separate fixture with 12,502 directories and one file reduced the median
edit-through-sync time from 127.971 to 87.255 ms. One of those three pairs
was slower. Inline fixture medians were 16.981 and 15.492 ms; file sync
alone did not get faster there. All 12 fixture arms recovered exactly with
the unchanged reader. The exact integration build `8dd82098a` passed the
focused suite (30 passed, one fault-injection-only test ignored) and both
64-file mounted recovery smoke arms. The smoke arms were not a timing test.

The [design](../../docs/design/bounded-metadata-publication.md#derive-the-successor-key-set-from-admitted-pages)
still requires a full read and hash of both flat transcripts, plus a full
predecessor index. The test did not meter individual page reads or establish
physical power-loss behavior.

| Input or evidence | SHA-256 |
| --- | --- |
| Real prefix archive | `5bec31fbf4ee1cc4c790670f2c20bf0b41e3b1a36bae08a83f75838224a03ed2` |
| Prefix path and byte oracle | `14968931443a661d822b2cb25381f5e85b3111a331e01b8c6cc31d6f4169345d` |
| Installed prefix control | `e768057a0f682c8b8dddcc3c55da88cd036eedcbd48c1c04d1163bb8c2d224bb` |
| Installed prefix change | `54ca7f99da01c3409819b203f531d10eed61a0d62e440e764d040cd77ee91b90` |
| Prefix log | `979532d42fc0a5185da6bbc671d15270bb1a78d9b4dd671db569439038aad491` |
| Synthetic fixture log | `110af0545245b4270579429cbd8ff429581a27c64ed27e87523235365ac72b28` |
| Integration checks log | `0118de49dc1dd97f3428874578234b101c3cbff67318e6226b76ffc5219211ef` |
