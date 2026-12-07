(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Strings.String.
Import ListNotations.
Section Walk.
Context {Placement : Type}.
Variable equal : Placement -> Placement -> bool.
Hypothesis reflects : forall a b, equal a b = true <-> a = b.
Variable authentic : Placement -> bool.
(* The mark is for this one locked walk. A subsequent edge cannot run
   after a read failure. Match full member, position, allocation identity,
   frame identity, size and digest, not only physical offset. *)
Definition observation (seen : option Placement) p :=
  match seen with None => authentic p | Some q => equal q p end.
Theorem no_lost_authentication seen p :
  (forall q, seen = Some q -> authentic q = true) ->
  observation seen p = true -> authentic p = true.
Proof.
  intros H; destruct seen as [q|]; simpl; auto.
  intros E; apply reflects in E; subst; auto.
Qed.
Theorem conflicting_binding_refused p q : p <> q -> observation (Some q) p = false.
Proof.
  intros N; simpl; destruct (equal q p) eqn:E; auto.
  apply reflects in E; subst; contradiction.
Qed.
End Walk.
Local Open Scope string_scope.
Set Printing Width 10000.
Redirect "read-shared-frame" Eval compute in "match prior { None => true, Some(_) => false }".
