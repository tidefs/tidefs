(* SPDX-License-Identifier: GPL-2.0-only *)
From Stdlib Require Import List Arith Bool Lia.
Import ListNotations.

Inductive effect := Write | Sync.
Definition operation_trace (write_ok sync_ok : bool) : list effect :=
  if write_ok then [Write; Sync] else [Write].
Definition acknowledged (write_ok sync_ok : bool) := write_ok && sync_ok.

(* Boundary clocks, in order; the model says nothing about internal work,
   clock cost, or equivalence of backends. A failed operation emits no sample. *)
Definition observe (before_write after_write after_sync : nat)
    (write_ok sync_ok : bool) : list effect * option (nat * nat) :=
  (operation_trace write_ok sync_ok,
   if acknowledged write_ok sync_ok
   then Some (after_write - before_write, after_sync - after_write)
   else None).

Theorem observation_does_not_change_effects : forall a b c w s,
  fst (observe a b c w s) = operation_trace w s.
Proof. reflexivity. Qed.

Theorem samples_only_after_acknowledgment : forall a b c w s x y,
  snd (observe a b c w s) = Some (x,y) -> w = true /\ s = true.
Proof. intros a b c [] []; simpl; intros; try discriminate; auto. Qed.

Theorem adjacent_phases_sum_to_the_measured_interval : forall a b c x y,
  a <= b -> b <= c -> snd (observe a b c true true) = Some (x,y) ->
  x + y = c - a.
Proof. unfold observe; simpl; intros; injection H1 as <- <-; lia. Qed.

Theorem phase_interval_within_the_original_sample : forall start a b c finish x y,
  start <= a -> a <= b -> b <= c -> c <= finish ->
  snd (observe a b c true true) = Some (x,y) -> x+y <= finish-start.
Proof.
  intros start a b c finish x y H0 H1 H2 H3 H4.
  pose proof (adjacent_phases_sum_to_the_measured_interval a b c x y H1 H2 H4).
  lia.
Qed.
Print Assumptions observation_does_not_change_effects.
Print Assumptions samples_only_after_acknowledgment.
Print Assumptions adjacent_phases_sum_to_the_measured_interval.
Print Assumptions phase_interval_within_the_original_sample.
