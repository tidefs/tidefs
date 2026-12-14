# Pool label read errors

In a disposable Linux guest with a C compiler and Python 3.11 or newer,
run the fixture with a dynamically linked `tidefsctl` build:

```sh
sudo python3 validation/pool-label-read/run.py /path/to/tidefsctl
```

The fixture creates two private regular-file members and labels one through
`tidefsctl pool create --no-mount`. It injects an I/O error at the primary
label prefix, its extension, and the backup label prefix. Both text and JSON
scans must fail without printing a partial inventory or changing either image.
Pass `--diagnostics` with a diagnostics-enabled CLI to also check that
`diag --devices` keeps the healthy Pool entry beside a label read error and
reports the omitted input without its path.
A directory, a named pipe without writers, and an alias to that pipe are
rejected without publishing an inventory. An alias to the labeled regular
file still reports its identity and capacity. Passing the same member twice,
by its original path, a symlink, or a hard link, must fail without a partial
inventory in either output format.
JSON discovery also refuses paths with non-UTF-8 bytes without printing
a partial inventory. A valid UTF-8 path containing the literal replacement
character is reported unchanged.
A readable blank member and a valid backup with a blank primary are controls.
The fixture also changes one checksum byte per copy. One damaged copy leaves
the verified backup usable. With both checksums invalid, the scan reports the
damage without asserting an identity or changing either image.
The same checks apply when an invalid Pool state prevents the current-version
label from decoding before its checksum is checked.
The fixture also changes the version in the primary copy, the backup copy,
and then both. An unsupported version must refuse discovery in text and JSON
without publishing a partial inventory or changing either image, even if the
other copy has a valid current version. This is a synthetic header change;
the fixture does not test a real future format, a physical device, or a failed
write.
