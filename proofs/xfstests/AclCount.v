(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.

(* One access ACL. Candidate structure and caller authority are assumed;
   this models count admission and the exact selected entries, not decoding. *)
Section CountLimit.
Context {entry : Type}.

Definition replace (limit : nat) (current candidate : list entry)
  : bool * list entry :=
  if length candidate <=? limit then (true, candidate) else (false, current).

Theorem admitted_selects_exact_candidate limit current candidate :
  length candidate <= limit -> replace limit current candidate = (true, candidate).
Proof. unfold replace. intros H. now rewrite (proj2 (Nat.leb_le _ _) H). Qed.

Theorem oversized_preserves_exact_predecessor limit current candidate :
  limit < length candidate -> replace limit current candidate = (false, current).
Proof. unfold replace. intros H. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

Theorem exact_limit_then_overflow limit current at_limit oversized :
  length at_limit = limit -> limit < length oversized ->
  replace limit current at_limit = (true, at_limit) /\
  replace limit (snd (replace limit current at_limit)) oversized = (false, at_limit).
Proof.
  intros E H. rewrite admitted_selects_exact_candidate by (rewrite E; apply Nat.le_refl).
  split; [reflexivity | now apply oversized_preserves_exact_predecessor].
Qed.
End CountLimit.

(* The TideFS companion instantiates the row's relative counts at 32.
   Distinct entry values make preserved contents stronger than a count match. *)
Example tidefs_count_sequence :
  let below := seq 1 31 in
  let max_acl := seq 2 32 in
  let over := seq 3 33 in
  let mid := seq 4 16 in
  let next := seq 5 17 in
  replace 32 [] below = (true, below) /\
  replace 32 below max_acl = (true, max_acl) /\
  replace 32 max_acl over = (false, max_acl) /\
  replace 32 max_acl mid = (true, mid) /\
  replace 32 mid next = (true, next).
Proof. repeat split; reflexivity. Qed.
