# Offline Pool destroy admission

Run `python3 -I validation/pool-destroy-admission/run.py /path/to/installed/tidefsctl`
on a disposable Linux guest with `/dev/fuse`, a private `/run/tidefs`, and
`TMPDIR` on a filesystem that admits TideFS file members. The test only destroys
the two disposable members it creates for each case.

Missing confirmation, a wrong UUID even with `--force`, a missing member, and
a live FUSE owner must all refuse without changing either member. After clean
export, the exact UUID authorizes the operation. Check both label families in
plain and zeroing modes, and confirm that read-only and writable imports refuse.
Whole data-region hashes must match before and after the operation. This does
not test an interruption during either label-family update or zeroing.
