(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List.

(* The bool observations must come from the complete selected graph and
   verified physical evidence. A row is a pair of unique immutable births,
   not a speculative preparation or an arbitrary equal logical key. *)
Record pair := { subject : nat; receipt : nat }.
Section Retirement.
  Variables (from_selected_ancestry exact_pair protected : pair -> bool).
  Variable complete : bool.
  Definition can_retire p :=
    complete && from_selected_ancestry p && exact_pair p && negb (protected p).
  Definition checkpoint p selected_pair := negb (selected_pair && can_retire p).

  Theorem projected_pair_remains_with_any_protection p activated :
    protected p = true -> checkpoint p activated = true.
  Proof. unfold checkpoint, can_retire. intros H. rewrite H. destruct complete, activated, (from_selected_ancestry p), (exact_pair p); reflexivity. Qed.

  Theorem selected_pair_cannot_retire_from_preparation p :
    from_selected_ancestry p = false -> checkpoint p true = true.
  Proof. unfold checkpoint, can_retire. intros H. rewrite H. destruct complete; reflexivity. Qed.

  Theorem incomplete_scan_keeps_every_pair p activated :
    complete = false -> checkpoint p activated = true.
  Proof. unfold checkpoint, can_retire. intros ->. destruct activated; reflexivity. Qed.

  Theorem no_retirement_without_exact_pair p :
    checkpoint p true = false -> exact_pair p = true.
  Proof.
    unfold checkpoint, can_retire. destruct complete, (from_selected_ancestry p), (exact_pair p); simpl; try discriminate; auto.
  Qed.

  Theorem predecessor_required_until_cutover p : checkpoint p false = true.
  Proof. reflexivity. Qed.
End Retirement.

Print Assumptions projected_pair_remains_with_any_protection.
Print Assumptions selected_pair_cannot_retire_from_preparation.
Print Assumptions incomplete_scan_keeps_every_pair.
Print Assumptions no_retirement_without_exact_pair.
Print Assumptions predecessor_required_until_cutover.
