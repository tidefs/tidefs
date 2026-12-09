(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

Section PoolExecution.
Variable ready : nat -> bool.

(* Body admission checks its own backed credit and declared dependencies,
   not a Pool-wide queue head or the state of the root publisher. *)
Definition body_ready (credit : bool) (dependencies : list nat) :=
  credit && forallb ready dependencies.

Theorem no_unrelated_body_blocks_admission parked dependencies credit :
  ~ In parked dependencies ->
  (forall dep, In dep dependencies -> ready dep = true) ->
  credit = true -> body_ready credit dependencies = true.
Proof.
  intros _ S ->. cbn. now apply forallb_forall.
Qed.

Theorem a_declared_dependency_cannot_be_bypassed missing dependencies credit :
  In missing dependencies -> ready missing = false ->
  body_ready credit dependencies = false.
Proof.
  intros InDeps Missing. destruct (body_ready credit dependencies) eqn:E; [|reflexivity].
  apply andb_true_iff in E as [_ Ready]. apply forallb_forall with (x := missing) in Ready;
    congruence.
Qed.

Definition may_select busy current expected dependencies :=
  negb busy && (current =? expected) && body_ready true dependencies.

Theorem exclusive_exact_ready_selection busy current expected dependencies :
  may_select busy current expected dependencies = true ->
  busy = false /\ current = expected /\ (forall dep, In dep dependencies -> ready dep = true).
Proof.
  unfold may_select, body_ready. cbn. repeat rewrite andb_true_iff.
  intros [[Idle Same] Ready]. apply negb_true_iff in Idle. apply Nat.eqb_eq in Same.
  repeat split; auto.
  intros dep Member. exact (proj1 (forallb_forall ready dependencies) Ready dep Member).
Qed.
End PoolExecution.

Print Assumptions no_unrelated_body_blocks_admission.
Print Assumptions exclusive_exact_ready_selection.
