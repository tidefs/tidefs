# Canonical frame checker

`FrameCheck.v` contains three combinational Kôika circuits: `header_error`,
`padding_error` and `verdict`. On each accepted 256-bit beat, the caller feeds
back the first two outputs as sticky errors. Byte 0 occupies bits 7:0. The
first two beats must match the independent manifest header exactly. On later
beats, a nonzero byte at or beyond `64 + payload_len` sets the padding error.
Lengths above 4032 fail independently of the padding calculation.

After the final beat, the caller evaluates `verdict` with the **updated**
flags. In priority order its codes are 1 (wrong received size), 2 (payload
too large), 3 (header or kind), 4 (noncanonical padding), 6 (hash not ready),
5 (digest mismatch), and 0 (matched). These are internal datapath codes,
not completion descriptors. Code 0 does not certify storage or durability.

The caller must hold the command stable, clear the flags for a new frame,
deliver each beat once in order, supply a non-wrapping received length and
bind the completed digest to **these same bytes**. The combinational checker
cannot enforce any of those obligations. `FrameReplay.v` is a testbench, not
the frame controller. The Rust vector generator supplies the actual BLAKE3
digest; there is no hardware hash engine, receipt join or board path here.

## Recheck

Use the repository's Rust toolchain, Coq 8.20.1 (`coqc` and `coqchk`), and
Kôika `mit-plv/koika` at `8921e30434d9e351c49df84c9aa14e72b0456ad0`.
`KOIKA_COQ_DIR` must contain `CircuitSemantics.vo` and its dependencies
compiled with that Coq and the logical path `-R . Koika`. From the TideFS root:

```sh
set -eu
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$scratch/target}"
cargo run --quiet --locked -p tidefs-canonical-frame --example circuit_vectors \
  > "$scratch/FrameVectors.v"
gateware/frame/check.sh "$KOIKA_COQ_DIR" "$scratch/FrameVectors.v"
```

The generated examples compare the interpreted circuits with the production
Rust verifier on completed hashes, including malformed frames with matching
hashes. Pending-hash examples check that neither equality nor inequality
is terminal success before the producer signals completion. The script
rechecks the proof objects with `coqchk`. The lane reduction and decision
theorems quantify over all pin assignments; they do not prove that the
Rust verifier and an entire FPGA participant refine one another. No RTL
emission, synthesis, timing or physical board result is implied.
