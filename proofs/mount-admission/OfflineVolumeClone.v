(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter plans against the selected catalog and retains the same Pool
   claim. The writer compares the exact snapshot reference and, for nested
   targets, the destination parent identity before publishing. *)
Definition activate_clone_writer claim source_valid destination_valid :=
  claim && source_valid && destination_valid.

Definition may_publish_clone claim source_valid destination_valid same_snapshot same_parent :=
  activate_clone_writer claim source_valid destination_valid && same_snapshot && same_parent.

Theorem invalid_clone_operand_cannot_activate claim source destination :
  source = false \/ destination = false ->
  activate_clone_writer claim source destination = false.
Proof. destruct claim, source, destination; cbn; intuition discriminate. Qed.

Theorem clone_publication_needs_the_admitted_snapshot_and_parent claim source destination same_snapshot same_parent :
  may_publish_clone claim source destination same_snapshot same_parent = true ->
  claim = true /\ source = true /\ destination = true /\ same_snapshot = true /\ same_parent = true.
Proof. destruct claim, source, destination, same_snapshot, same_parent; cbn; intuition discriminate. Qed.

Print Assumptions invalid_clone_operand_cannot_activate.
Print Assumptions clone_publication_needs_the_admitted_snapshot_and_parent.

(* Promotion and deletion must also rejoin the checked identity and lineage. *)
Definition may_publish_clone_change claim valid_target same_clone same_lineage :=
  claim && valid_target && same_clone && same_lineage.

Theorem clone_change_needs_the_admitted_target claim valid same_clone same_lineage :
  may_publish_clone_change claim valid same_clone same_lineage = true ->
  claim = true /\ valid = true /\ same_clone = true /\ same_lineage = true.
Proof. destruct claim, valid, same_clone, same_lineage; cbn; intuition discriminate. Qed.

Print Assumptions clone_change_needs_the_admitted_target.
