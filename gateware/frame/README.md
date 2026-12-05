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
the frame controller.

## Fixed-frame hash engine

`FrameHash.v` is the scheduled Kôika engine. It consumes 128 ordered beats,
compressing each pair as one 64-byte block. One round datapath serves all 64
leaf blocks, the two parents of adjacent chunks, and the final root. The root
uses the `PARENT | ROOT` flags; an ordinary parent chaining value is not the
frame digest. Input counters, flags, and chaining values are internal. No caller
can supply a candidate digest to the engine.

The engine samples one `Exchange` port per tick. The two buses use the
following bit assignments; bits 255:0 carry the earliest byte in bits 7:0.

| Direction | Control bits (high to low) | Bits 255:0 |
| --- | --- | --- |
| Engine to caller | 258 ready for start, 257 ready for beat, 256 result valid | Digest if valid, otherwise zero |
| Caller to engine | 259 reset, 258 start, 257 beat valid, 256 take result | Beat if accepted |

Reset wins over every transfer on that tick. Outside reset, a transfer needs
both signals (e.g. beat valid **and** ready). Start does not transfer a beat
on the same tick. The engine stalls on missing input, ignores new commands
while busy, and holds the result until taken or reset. Reset invalidates the
context; it does not erase every register or cancel DMA. The caller must not
resume an old stream after reset. The engine has no operation ID and does
not establish storage identity or fence completion.

`HashReplay.v` drives the actual scheduled rule and supplies its result to
the frame-checker testbench. Cases cover a partial last block, stalls, reset
one round before root completion, reuse with a different frame, an altered
payload and nonzero padding. `HashCircuit.v` applies the pinned compiler
theorem to this rule and the constant-propagated next-register circuits.
It establishes one-step correspondence, not correctness of BLAKE3 for every
input. The frame/manifest controller, persistence join, RTL emission and
board integration remain separate obligations.

## Recheck

Use the repository's Rust toolchain, Coq 8.20.1 (`coqc` and `coqchk`), and
Kôika `mit-plv/koika` at `8921e30434d9e351c49df84c9aa14e72b0456ad0`.
`KOIKA_COQ_DIR` must contain `CircuitSemantics.vo`, `TypeInference.vo`,
`Parsing.vo`, `Desugaring.vo`, `TypedSemantics.vo`,
`CompilerCorrectness/Correctness.vo` and their dependencies, compiled with
that Coq and the logical path `-R . Koika`. Only those modules are required;
the full Kôika frontend is not used. From the TideFS root:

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
is terminal success before the producer signals completion. The four full-engine
traces are executable build assertions, not serialized proofs of individual
runs. The script rechecks the comparator examples and general theorem proof
objects with `coqchk`. The lane reduction and decision theorems quantify over
all pin assignments; they do not prove that the Rust verifier and an entire
FPGA participant refine one another.
