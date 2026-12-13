(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter plans against the selected catalog and retains the same Pool
   claim. The writer compares the exact snapshot reference before publishing. *)
Definition activate_clone_writer claim source_valid destination_valid :=
  claim && source_valid && destination_valid.

Definition may_publish_clone claim source_valid destination_valid same_snapshot :=
  activate_clone_writer claim source_valid destination_valid && same_snapshot.

Theorem invalid_clone_operand_cannot_activate claim source destination :
  source = false \/ destination = false ->
  activate_clone_writer claim source destination = false.
Proof. destruct claim, source, destination; cbn; intuition discriminate. Qed.

Theorem clone_publication_needs_the_admitted_snapshot claim source destination same :
  may_publish_clone claim source destination same = true ->
  claim = true /\ source = true /\ destination = true /\ same = true.
Proof. destruct claim, source, destination, same; cbn; intuition discriminate. Qed.

Print Assumptions invalid_clone_operand_cannot_activate.
Print Assumptions clone_publication_needs_the_admitted_snapshot.
