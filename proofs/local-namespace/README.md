# Local rename: proof and implementation boundary

`Rename.v` specifies ordinary rename, no-replace and exchange in a single directory, after writer admission, successful source lookup and name validation. `allowed` is a relation on inode identities, not a transcription of the Rust branches. `plan_exact` proves the selector returns exactly the allowed action. The directory theorems characterize lookup at both operands and every other name after a staged move or exchange. Refusal and same-inode success leave the directory unchanged.

`RenameRust.v` compiles the selector to three rows and proves that evaluating the target program still gives exactly the allowed action. Its small printer emits the Rust `match` expression included by `rename_action` in `crates/tidefs-local-member/src/namespace.rs`; there is no second runtime policy table.

Run `python3 proofs/local-namespace/check.py` with Rocq 9.3.0 and `rocqchk` on PATH. It recompiles both units, checks the compiled proof objects, audits theorem assumptions and compares the emitted bytes with `rename_policy.inc`. After an intentional model change use `--write`, review the diff, and rerun the check. Ordinary Cargo builds consume the checked-in expression and do not run Rocq.

**Trusted and still open:** the printer, output decoder, mapping of Rust enum constructors and `NonZeroU64` equality to the target, and Rust compiler. The model's map edits are not yet a Verus refinement of the actual `BTreeMap` wrapper. It does not prove inode-table or open-handle lifetime, root publication, crash recovery, FUSE translation or kernel behavior. Mounted tests are integration checks for those boundaries, not replacement proofs.
