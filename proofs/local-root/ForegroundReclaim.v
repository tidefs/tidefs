(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import SlotReuse SlotResume.
Import ListNotations.

(* Candidate offsets are measured in frames of the verified cut. The member
   walker supplies the protected addresses; install checks the cut again. *)
Definition limit := 256.
Definition candidates marked first remaining demand :=
  batch marked first (Nat.min remaining limit) demand.
Definition foreground marked first remaining demand enabled f :=
  let xs := candidates marked first remaining demand in
  if enabled && (length xs =? demand)
  then grant f true xs else [].

Theorem no_partial_grant marked first remaining demand enabled f :
  let xs := foreground marked first remaining demand enabled f in
  xs = [] \/ length xs = demand.
Proof.
  unfold foreground,grant. destruct (enabled && (_ =? _) ) eqn:E;
   [|now left]. apply andb_true_iff in E as [_ E]; apply Nat.eqb_eq in E.
  destruct (gate (allowed f) true);auto.
Qed.
Theorem granted_only_safe_bounded_slots marked first remaining demand enabled f s :
  In s (foreground marked first remaining demand enabled f) ->
  enabled = true /\ (forall c, f c = true) /\ first <= s < first + remaining /\
  s < first + limit /\ (forall p, marked p s = false).
Proof.
  unfold foreground; destruct (enabled && (_ =? _)) eqn:E; [|contradiction].
  apply andb_true_iff in E as [ON _]. intro I.
  apply published in I as [_ [H Q]]. unfold candidates in Q.
  apply granted_slot in Q as [[Lo Hi] Free].
  pose proof (Nat.le_min_l remaining limit);pose proof (Nat.le_min_r remaining limit).
  repeat split;auto;lia.
Qed.
