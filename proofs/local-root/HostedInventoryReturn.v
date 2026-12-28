(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive Return := NotSent | TerminalUnavailable | Exact | Contradiction | Unknown.
Inductive Decision := Defer | CompareAndCheck | Fence.
Definition decide (before_choice current predecessor : bool) (result : Return) :=
  match result with
  | Exact => CompareAndCheck
  | NotSent | TerminalUnavailable =>
      if before_choice && current && predecessor then Defer else Fence
  | Contradiction | Unknown => Fence
  end.
Definition choose compared receipt controls current := compared && receipt && controls && current.

Theorem no_unknown_deferral p c s : decide p c s Unknown = Fence.
Proof. reflexivity. Qed.
Theorem no_deferral_after_choice c s r : decide false c s r <> Defer.
Proof. destruct r; discriminate. Qed.
Theorem deferral_keeps_exact_predecessor p c s r :
  decide p c s r = Defer -> p = true /\ c = true /\ s = true.
Proof. destruct r, p, c, s; simpl; intros H; try discriminate; auto. Qed.
Theorem choice_requires_final_receipt a c t : choose a false c t = false.
Proof. unfold choose. destruct a; reflexivity. Qed.
