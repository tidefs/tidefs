# Captured canonical member: interrupted ublk takeover

`ublk-torn-takeover.img.zst` contains the complete 2,359,296-byte regular file from the [Linux block test](../../../../apps/tidefsctl/tests/canonical_block.rs), captured **after the second process died and before a writer reopened it**. It is not a reconstruction from the encoder. The member contains synthetic test data only. The uncompressed SHA-256 is `8b213e615e34fab7571b517fa908305f0be447df47bff2e551bb7f2327ec3ce5`.

1. In a private ARM64 Debian 7.3.7 guest, a 128 KiB canonical volume was exported over ublk. The application wrote 8 KiB at offset 12 KiB (byte `i % 239`) and issued `fsync`. Linux completed a flush and the server reported root generation 5.
2. The test killed the server with `SIGKILL`. The second server verified the member and began takeover. Its own `RLIMIT_FSIZE` allowed only bytes 0–87 of generation 6's backup descriptor at offset 1,314,816. The next write got `SIGXFSZ`. The primary remained at generation 4; the damaged backup still had generation 4's checksum. The odd pair, containing generation 5, was intact.
3. A third attachment read the promised data and zeros in an untouched range. No guest reboot or physical power cut occurred. No controller durability assumption was tested.

`cargo test --locked -p tidefs-local-member --test volume_pool captured_ublk` decompresses a private copy, verifies the retained digest and payload, refuses a floor of 6 on the cut, and performs a writable reimport. A new live run need not have the same digest or generation: Linux may split an application write into a different number of block requests. The live test uses the observed tip, not the capture's constants.

## Filesystem takeover: published root, damaged payload

`refused-filesystem-takeover.img.zst` is the complete member from `visible_takeover_is_not_authority_to_open_a_corrupt_filesystem`. The test changed the first byte of `final-check-file-payload` after writing both generation 4 descriptors but before returning the writer. Frame verification then refused ownership. This is a staged regular-file fault, not a process-kill or drive power-loss trace. To capture it again, set `TIDEFS_TEST_REFUSED_TAKEOVER_IMAGE` to a new file path when running that unit test. The Linux mount test decompresses the image, tries both modes and compares all bytes after each refusal. Restoring only the altered payload byte is its positive control.

`retired-volume.img.zst` and `retired-filesystem.img.zst` are separate test-only images captured from the retirement-aware local candidate `e6dedf0a`. On each 2,228,224-byte file the operator created a pool, created one dataset, and destroyed that dataset using its exact root digest. The producing reader confirmed the ID in its retired inventory at generation 5. Read-only status must distinguish the retired ID from live inventory. Attachment must not expose the retired ID. Repair and creation must not discard the record or allow ID reuse. The images contain no user data. Uncompressed SHA-256: volume `813c01276a887b9e39e924a6b546aad6b7f369249ec49dd3a5acca178c9875fc`, filesystem `d48a90397c9b8d0381c4293a8fe7bceae36713c8774c28867194ccb40105defc`.

`retired-before-window.img.zst` was captured from the same writer and volume workflow, followed by creation of a different filesystem. At generation 7 the generation-5 retirement is older than either retained root. Status can report the record but cannot claim to have seen the retirement. Uncompressed SHA-256: `de69b189f02a29825148a864e71d404df3b388cd200e02b551e62382fc318e96`.

`live-fs-with-retirement.img.zst` was captured from the retirement-aware writer used above. It created two filesystems, wrote `survivor` in the first and `retired-only` in the second, and retired only the second at generation 7. The read-only mount test uses the captured root digest and reads through the Linux mount. Uncompressed SHA-256: `a75b0851faed951b7bc0965662f7dee6bb343ba7f7492930fc516fdadbdc6c3e`.

`live-volume-with-retirement.img.zst` was captured from the same retirement-aware writer. It created two 16 KiB volumes, wrote distinct markers, then retired the second at generation 7. The block test expects the first volume’s marker at byte 8192 and zeros elsewhere. Uncompressed SHA-256: `805b3ffae48f84d204c2b0c3aa76f34bfbac85b17dbeb15ea26fd504de803a9e`.

## Volume whose member copy has been reused

`external-volume-after-reuse.img.zst` and `external-volume-after-reuse.tpack.zst`
are the member and pack from the two retained ext4 disks of the `reused` cut
in the single-pack writer test (`09c570eb`). After 64 writes to the original ublk
attachment, the test killed its VM. A newly booted reader checked both disks;
the root descriptors, member frames and pack bytes are from that capture. Only
the two identity labels were re-encoded for the current storage profile; their
checksums were recomputed.
Restoring ordinary files from the fixtures does not restore fs-verity. The
Linux guest test explicitly enables it on a fresh copy of the pack before use.

| File | Uncompressed bytes | SHA-256 |
| --- | ---: | --- |
| Member | 2,293,760 | `d2c2564a15ddaaeb2dc6da1438a3c06a1831382181883ddd94d372442da0c07c` |
| Pack | 8,192 | `8f1fbcb85397a80569ec1ddbb7712e1b0fd2c13a3180485fdaedcbd99682f3a4` |

At generation 73 the complete packed frame is absent from the member. The
20 KiB live image has byte `0x40` in page 0 and `0x96` in page 2; the snapshot
has `0x35` in page 2. All other bytes are zero. The test checks the live image
through the guest driver and the snapshot through the shared member reader.
