(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List.
Import ListNotations.

(* One already-admitted pair and one Pool owner. A checked observation is
   an input, not a proof of Rust, extent claims, syscalls, or media recovery. *)
Inductive stage := idle | posted | checked | selecting | selected | fenced.
Inductive event :=
| post
| prepare_done (barrier left right : bool) (observed : nat)
| select_post
| select_done (barrier : bool) (observed : nat)
| uncertain.

Definition step (prior : nat) (s : stage) (e : event) : stage :=
  match s, e with
  | idle, post => posted
  | posted, prepare_done barrier left_ok right_ok seen =>
      if barrier && left_ok && right_ok && Nat.eqb prior seen then checked else fenced
  | checked, select_post => selecting
  | selecting, select_done barrier seen =>
      if barrier && Nat.eqb prior seen then selected else fenced
  | posted, uncertain | checked, uncertain | selecting, uncertain => fenced
  | _, _ => s
  end.

Definition run p := fold_left (step p).

(* The bool pair is the one selected root's authorization of new leaves.
   There is no state with a selected half pair. *)
Definition visibility s := match s with selected => (true, true) | _ => (false, false) end.

Theorem no_half_selected s : fst (visibility s) = snd (visibility s).
Proof. now destruct s. Qed.

Theorem prepare_does_not_select p b l r seen :
  visibility (step p posted (prepare_done b l r seen)) = (false, false).
Proof. cbn. now destruct (b && l && r && (p =? seen)). Qed.

Theorem selecting_requires_both_observations p b l r seen :
  run p [post; prepare_done b l r seen; select_post] idle = selecting ->
  b = true /\ l = true /\ r = true /\ p = seen.
Proof.
  cbn. destruct (b && l && r && (p =? seen)) eqn:H; try discriminate.
  apply andb_true_iff in H as [H P]. apply Nat.eqb_eq in P.
  apply andb_true_iff in H as [H R]. apply andb_true_iff in H as [B L]. auto.
Qed.

Lemma fence_is_absorbing p events : run p events fenced = fenced.
Proof.
  induction events as [|e events IH]; [reflexivity|]. destruct e; exact IH.
Qed.

Theorem second_leaf_failure_never_selects p b l seen rest :
  run p ([post; prepare_done b l false seen] ++ rest) idle = fenced.
Proof. cbn. destruct b, l; apply fence_is_absorbing. Qed.

Theorem exact_pair_can_select p :
  visibility (run p [post; prepare_done true true true p; select_post; select_done true p] idle) = (true, true).
Proof. unfold run. simpl. rewrite Nat.eqb_refl. simpl. now rewrite Nat.eqb_refl. Qed.

Print Assumptions no_half_selected.
Print Assumptions prepare_does_not_select.
Print Assumptions selecting_requires_both_observations.
Print Assumptions second_leaf_failure_never_selects.
Print Assumptions exact_pair_can_select.
