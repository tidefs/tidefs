(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

Inductive stage := PrivatePack | DetachedWrite | PaidBody | SelectingBody | SelectingRoot.
Inductive outcome := Retain | Release | Fence.

Definition may_start (now deadline : nat) (ordinary_cut : bool) :=
  (now <? deadline) && ordinary_cut.

Definition cancel (s : stage) (guarded live terminal referenced : bool) : outcome :=
  if live then
    match s with
    | PrivatePack | PaidBody => Release
    | DetachedWrite => if guarded && terminal && negb referenced then Release else Fence
    | SelectingBody | SelectingRoot => Fence
    end
  else Fence.

Theorem unchanged_deadline_bounds_all_admissions now later deadline gate :
  deadline <= now -> now <= later -> may_start later deadline gate = false.
Proof.
  intros H H'. unfold may_start.
  assert (Hbound : deadline <= later) by exact (Nat.le_trans _ _ _ H H').
  assert (Hfalse : (later <? deadline) = false) by now apply Nat.ltb_ge.
  now rewrite Hfalse.
Qed.

Theorem dropped_selectors_cannot_turn_into_clean_refusal guarded live terminal referenced :
  cancel SelectingBody guarded live terminal referenced = Fence /\
  cancel SelectingRoot guarded live terminal referenced = Fence.
Proof. destruct live; split; reflexivity. Qed.

Theorem no_release_of_borrowed_terminal guarded live terminal :
  cancel DetachedWrite guarded live terminal true <> Release.
Proof. destruct guarded, live, terminal; discriminate. Qed.

Print Assumptions unchanged_deadline_bounds_all_admissions.
Print Assumptions dropped_selectors_cannot_turn_into_clean_refusal.
Print Assumptions no_release_of_borrowed_terminal.
