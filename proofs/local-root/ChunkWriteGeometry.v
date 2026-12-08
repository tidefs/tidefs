(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* A sparse manifest indexes byte ranges, not absolute byte offsets. A
   rewrite may inherit a reference only in the predecessor's coordinates. *)
Definition writer_grain (stored : option nat) (configured : nat) :=
  match stored with Some g => g | None => configured end.

Theorem reopened_chunk_address g new_default index within :
  index * writer_grain (Some g) new_default + within = index * g + within.
Proof. reflexivity. Qed.

Theorem byte_in_reopened_chunk g new_default pos :
  0 < g ->
  let w := writer_grain (Some g) new_default in
  (pos / w) * g + pos mod w = pos /\ pos mod w < g.
Proof.
  intros H. cbn. split.
  - rewrite Nat.mul_comm. symmetry. apply Nat.div_mod. lia.
  - apply Nat.mod_upper_bound. lia.
Qed.
