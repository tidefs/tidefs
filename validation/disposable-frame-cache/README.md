# Read-only canonical ublk cache experiment

This experiment is not a product mode. Run `python3 run.py TIDEFSCTL SCRATCH`
with the experiment binary as root in an idle disposable Linux guest with
ublk support. The runner damages only files it creates under `SCRATCH`.
It checks a repeated frame, member and cache corruption independently and
in combination, catalog refusal while data is cached, and cache removal
and cold reattach. It uses direct block reads and checks every byte.

The prototype uses an anonymous preallocated 1 MiB file and direct I/O.
Only a repeatedly selected data frame is written; every hit checks the
full frame against the independently selected map. No cache index survives
close or process death. The fixture uses a regular file on guest ext4;
this is not physical NVMe validation.
