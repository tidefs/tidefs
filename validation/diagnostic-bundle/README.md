# Verify file-output diagnostics after a killed process

Use Linux with a dynamically linked development `tidefsctl` built with
`--features diagnostics`, a C compiler, Python 3, and an ext4 scratch directory. This check creates only its own
scratch files. It does not need any Pool or mount privileges.

```sh
probe=$PWD/validation/diagnostic-bundle
cc -std=c17 -O2 -Wall -Wextra -Werror -fPIC -shared \
  -o "$SCRATCH/stage-fault.so" "$probe/stage-fault.c" -ldl
python3 -I -B "$probe/run.py" "$CLI" "$SCRATCH" "$SCRATCH/stage-fault.so"
```

The helper writes the first 64 bytes of the bundle, then stops the CLI.
The runner verifies that the partial file exists with mode `0600`, kills
that CLI, and checks that no staging or final file remains. Pass `--stock`
to check the earlier behavior: the partial staging file remains but no
final bundle appears.

The other checks use the same command with two concurrent writers and
occupied names. Both numbered receipts must describe separate complete
redacted bundles; the occupied names must keep their original bytes.
When the helper fails the final directory sync, the command must exit 1,
name the complete file on stderr, and omit the success receipt.

This test covers process loss on ext4, not power loss. A destination that
requires named staging can still retain a staging file after a kill.
`diag --json` is not affected.
