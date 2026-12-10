(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One optional-action entry. Scope is an exact identity, not a sampled
   counter: the owner allocates a new scope when any binding changes.
   A passing window already met the independent measured proposal gate. *)
Record window := Window {
  scope : nat;
  ordinal : nat;
  opened : nat;
  closed : nat;
  passes : bool;
}.

Definition fresh now age current w :=
  (scope w =? current) && (opened w <? closed w) && (closed w <=? now)
    && (now - closed w <=? age) && passes w.

Definition eligible now age current not_before consumed busy pressure first second :=
  negb busy && negb pressure && fresh now age current first
    && fresh now age current second && (not_before <=? opened first)
    && (consumed <=? opened first) && (closed first <=? opened second)
    && (S (ordinal first) =? ordinal second).

(* Use at the serialized acceptance step, not when merely ranking options.
   The caller consumes this boundary together with accepting the proposal. *)
Definition accept now age current not_before consumed busy pressure first second :=
  if eligible now age current not_before consumed busy pressure first second
  then Some (closed second) else None.

Lemma fresh_window now age current w : fresh now age current w = true ->
  scope w = current /\ opened w < closed w /\ closed w <= now /\
  now - closed w <= age /\ passes w = true.
Proof.
  unfold fresh. rewrite !andb_true_iff, Nat.eqb_eq, Nat.ltb_lt, !Nat.leb_le.
  tauto.
Qed.

Theorem accept_requires_two_fresh_ordered_windows now age current ready used busy pressure a b next :
  accept now age current ready used busy pressure a b = Some next ->
  busy = false /\ pressure = false /\
  fresh now age current a = true /\ fresh now age current b = true /\
  ready <= opened a /\ used <= opened a /\ closed a <= opened b /\
  S (ordinal a) = ordinal b /\ next = closed b.
Proof.
  unfold accept. destruct (eligible now age current ready used busy pressure a b) eqn:E;
    [|discriminate]. intros H. inversion H; subst next.
  unfold eligible in E. rewrite !andb_true_iff, !negb_true_iff, !Nat.leb_le, Nat.eqb_eq in E.
  tauto.
Qed.

Theorem a_consumed_window_cannot_start_another_pair now age current ready used busy pressure a b :
  opened a < used -> accept now age current ready used busy pressure a b = None.
Proof.
  intros Consumed. destruct (accept now age current ready used busy pressure a b) eqn:E;
    [|reflexivity]. apply accept_requires_two_fresh_ordered_windows in E as
    [_ [_ [_ [_ [_ [Watermark _]]]]]]. lia.
Qed.

Theorem accepted_windows_cannot_start_another_pair now later age current ready used busy pressure a b next w :
  accept now age current ready used busy pressure a b = Some next ->
  accept later age current ready next false false a w = None /\
  accept later age current ready next false false b w = None.
Proof.
  intros H. apply accept_requires_two_fresh_ordered_windows in H as
    [_ [_ [F [G [_ [_ [Order [_ ->]]]]]]]].
  apply fresh_window in F as [_ [A _]]. apply fresh_window in G as [_ [B _]].
  split; apply a_consumed_window_cannot_start_another_pair; lia.
Qed.

Theorem recovery_cut_rejects_an_earlier_open now age current ready used busy pressure a b :
  opened a < ready -> accept now age current ready used busy pressure a b = None.
Proof.
  intros Earlier. destruct (accept now age current ready used busy pressure a b) eqn:E;
    [|reflexivity]. apply accept_requires_two_fresh_ordered_windows in E as
    [_ [_ [_ [_ [After _]]]]]. lia.
Qed.

Example matching_nonoverlapping_windows_can_accept :
  accept 16 8 1 4 0 false false (Window 1 7 4 8 true) (Window 1 8 9 14 true) = Some 14.
Proof. reflexivity. Qed.

Example overlap_and_relabelled_scope_are_not_new_demand :
  accept 16 8 1 4 0 false false (Window 1 7 4 10 true) (Window 1 8 9 14 true) = None /\
  accept 16 8 2 4 0 false false (Window 1 7 4 8 true) (Window 2 8 9 14 true) = None.
Proof. split; reflexivity. Qed.

Example cooldown_and_pressure_do_not_bank_windows :
  accept 16 8 1 5 0 false false (Window 1 7 4 8 true) (Window 1 8 9 14 true) = None /\
  accept 16 8 1 4 0 false true (Window 1 7 4 8 true) (Window 1 8 9 14 true) = None.
Proof. split; reflexivity. Qed.

Example a_failed_middle_window_cannot_be_skipped :
  accept 16 8 1 4 0 false false (Window 1 7 4 8 true) (Window 1 9 9 14 true) = None.
Proof. reflexivity. Qed.

Example a_fresh_second_window_cannot_revive_an_expired_first :
  accept 17 8 1 4 0 false false (Window 1 7 4 8 true) (Window 1 8 9 14 true) = None.
Proof. reflexivity. Qed.

Example a_live_action_blocks_another_acceptance :
  accept 16 8 1 4 0 true false (Window 1 7 4 8 true) (Window 1 8 9 14 true) = None.
Proof. reflexivity. Qed.
