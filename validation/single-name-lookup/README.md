# Mounted single-name lookup

On disposable Linux with `/dev/fuse`, mount privileges, `findmnt`, `fusermount3`,
and Python 3, run:

```sh
python3 validation/single-name-lookup/run.py "$private_scratch" "$baseline_cli" "$candidate_cli"
```

The runner creates a new file-backed Pool and measures the first `stat` of each
of eight narrow and eight wide directories after each fresh read-only mount.
Each CLI reads the same fixture, in alternating order. The files are already
recovered when timing starts; host caches are not dropped. It verifies inode
identity, a missing name, durable rename and removal, and a surviving hard
link through clean export and reopen. It leaves logs and the sparse image in
private scratch. Use `--width 256 --rounds 1` for a smaller check.
