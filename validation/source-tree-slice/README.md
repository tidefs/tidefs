# Recreate the Linux 7.0 selftests archive slice

Start with the trusted, uncompressed upstream `linux-7.0.tar`. Use Python
3.11 or later and an existing private scratch directory outside the checkout.
The script verifies the input SHA-256, preserves the subtree's directory
modes, links and file bytes, and verifies the resulting archive and oracle
against the exact inputs used in the earlier mirror comparison:

```sh
bash validation/source-tree-slice/prepare.sh "$LINUX_TAR" "$SCRATCH"
```

The reported directory contains `selftests.tar` and `selftests.json`. Use the
same files on both backends with `scripts/tidefs-source-tree-check.py`.
The slice has 5,198 paths and 25,128,021 file bytes. Recreating it neither
runs the mounted comparison nor qualifies the full Linux source workload.
