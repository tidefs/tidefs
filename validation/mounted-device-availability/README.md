# Administrative mirror exclusion and readmission over FUSE

Run `python3 -I validation/mounted-device-availability/run.py /path/to/installed/tidefsctl`
in a private Linux mount namespace with `/dev/fuse`, an empty `/run/tidefs`,
and `TMPDIR` on a filesystem that admits TideFS regular-file members.
The fixture creates and removes two disposable 128 MiB member images.

It checks `device offline` against a held file and a new create, exports and
reimports with exclusion intact, and refuses to bring the member back online
after changing one byte of a receipt-bound payload. The refused operations
must preserve both member hashes. After restoring the byte, `device online`
must verify the retained receipts and permit a synced write. A fresh read-only
import then verifies both live files, scrub, and exact snapshot extraction.
This does not test physical detachment, spare activation, or power loss.
