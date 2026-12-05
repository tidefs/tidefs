# Local rename: proof and implementation boundary

`Rename.v` specifies ordinary rename, no-replace and exchange in a single directory, after writer admission, successful source lookup and name validation. `allowed` is a relation on inode identities, not a transcription of the Rust branches. `plan_exact` proves the selector returns exactly the allowed action. The directory theorems characterize lookup at both operands and every other name after a staged move or exchange. Refusal and same-inode success leave the directory unchanged.

`RenameRust.v` compiles the selector to three rows and proves that evaluating the target program still gives exactly the allowed action. Its small printer emits the Rust `match` expression included by `rename_action` in `crates/tidefs-local-member/src/namespace.rs`; there is no second runtime policy table.

`RenameEffects.v` models the mutations on the private directory clone. `compiled_rename_refines` relates every lookup in the edited map to `stage` and checks the result returned to the caller. A move reports the previous destination as a candidate for last-link checking; an exchange reports no candidate. `EmitRenameEffects.v` emits the Rust map calls and returns used by `stage_rename`; the caller publishes only on `RenameEffect::Publish`.

Run `python3 proofs/local-namespace/check.py` with Rocq 9.3.0 and `rocqchk` on PATH. It recompiles the units, checks proof objects and assumptions, and compares both emitted expressions byte for byte with the ones Rust includes. After an intentional model change use `--write`, review the diff, and rerun the check. Ordinary Cargo builds consume the checked-in expressions and do not run Rocq.

**Map contract.** Removing a key changes only that key’s lookup to `None`. Inserting changes only that key’s lookup to the new value and returns its previous value. The proof takes these three laws as premises; it does not verify the standard library. The wrapper must use a private clone, resolve the source on the same map, and use the same raw names and inode equality for lookup and edit.

**Still trusted or open:** the printers and output decoder, Rust primitive semantics and compiler, and the wrapper preconditions above. This is not a Verus proof of the Rust collection or persistence code. Last-link deletion, open-handle lifetime and root publication/crash recovery are separate obligations, as are FUSE translation and kernel behavior. Mounted tests check these boundaries but do not prove them.
