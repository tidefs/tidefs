# Captured canonical member: interrupted ublk takeover

`ublk-torn-takeover.img.zst` contains the complete 2,359,296-byte regular file from the [Linux block test](../../../../apps/tidefsctl/tests/canonical_block.rs), captured **after the second process died and before a writer reopened it**. It is not a reconstruction from the encoder. The member contains synthetic test data only. The uncompressed SHA-256 is `8b213e615e34fab7571b517fa908305f0be447df47bff2e551bb7f2327ec3ce5`.

1. In a private ARM64 Debian 7.3.7 guest, a 128 KiB canonical volume was exported over ublk. The application wrote 8 KiB at offset 12 KiB (byte `i % 239`) and issued `fsync`. Linux completed a flush and the server reported root generation 5.
2. The test killed the server with `SIGKILL`. The second server verified the member and began takeover. Its own `RLIMIT_FSIZE` allowed only bytes 0–87 of generation 6's backup descriptor at offset 1,314,816. The next write got `SIGXFSZ`. The primary remained at generation 4; the damaged backup still had generation 4's checksum. The odd pair, containing generation 5, was intact.
3. A third attachment read the promised data and zeros in an untouched range. No guest reboot or physical power cut occurred. No controller durability assumption was tested.

`cargo test --locked -p tidefs-local-member --test volume_pool captured_ublk` decompresses a private copy, verifies the retained digest and payload, refuses a floor of 6 on the cut, and performs a writable reimport. A new live run need not have the same digest or generation: Linux may split an application write into a different number of block requests. The live test uses the observed tip, not the capture's constants.

## Filesystem takeover: published root, damaged payload

`refused-filesystem-takeover.img.zst` is the complete member from `visible_takeover_is_not_authority_to_open_a_corrupt_filesystem`. The test changed the first byte of `final-check-file-payload` after writing both generation 4 descriptors but before returning the writer. Frame verification then refused ownership. This is a staged regular-file fault, not a process-kill or drive power-loss trace. To capture it again, set `TIDEFS_TEST_REFUSED_TAKEOVER_IMAGE` to a new file path when running that unit test. The Linux mount test decompresses the image, tries both modes and compares all bytes after each refusal. Restoring only the altered payload byte is its positive control.
