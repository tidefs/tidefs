(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* A root's exact receipt, predecessor and every target have been prepared
   before a member can start. Durable completion of either normal selector
   copy can expose the prepared receipt after a cut; if both old normals
   remain valid, the staged witness does not select the successor.

   The model treats each receipt/body and each successful read of its exact
   bytes as opaque facts. It assumes the existing per-member selector and
   full-roster recovery accept only these exact observations. *)
Inductive choice := Parent | Successor.
Definition recovered a b c :=
  match a, b, c with Parent, Parent, Parent => Parent | _, _, _ => Successor end.

Inductive outcome := Unstarted | Running | Failed | Verified.
Definition finished x :=
  match x with Running => false | _ => true end.
Definition succeeded x :=
  match x with Verified => true | _ => false end.
Definition selected_after_join a b c all_receipts :=
  succeeded a && succeeded b && succeeded c && all_receipts.
Definition needs_recovery a b c all_receipts :=
  finished a && finished b && finished c && negb (selected_after_join a b c all_receipts).

Theorem no_ack_before_all_local_and_roster_checks a b c exact :
  selected_after_join a b c exact = true ->
  a = Verified /\ b = Verified /\ c = Verified /\ exact = true.
Proof. destruct a,b,c,exact; cbn; intuition discriminate. Qed.

Theorem no_ack_if_worker_active a b c exact :
  a = Running \/ b = Running \/ c = Running ->
  selected_after_join a b c exact = false.
Proof. destruct a,b,c,exact; cbn; intuition discriminate. Qed.

Theorem failure_after_join_stays_fenced a b c exact :
  finished a = true -> finished b = true -> finished c = true ->
  (a = Failed \/ b = Failed \/ c = Failed) ->
  needs_recovery a b c exact = true.
Proof. destruct a,b,c,exact; cbn; intuition discriminate. Qed.

Theorem any_successor_copy_in_complete_roster_requires_same_successor a b c :
  recovered a b c = Successor <-> a = Successor \/ b = Successor \/ c = Successor.
Proof. destruct a,b,c; cbn; intuition discriminate. Qed.

Theorem reorder_does_not_change_exact_recovery a b c :
  recovered a b c = recovered c a b.
Proof. destruct a,b,c; reflexivity. Qed.

(* This fact is only for a complete roster. An interrupted write cannot be
   admitted degraded under the independent clean-export check. *)
Print Assumptions no_ack_before_all_local_and_roster_checks.
Print Assumptions no_ack_if_worker_active.
Print Assumptions failure_after_join_stays_fenced.
Print Assumptions any_successor_copy_in_complete_roster_requires_same_successor.
Print Assumptions reorder_does_not_change_exact_recovery.
