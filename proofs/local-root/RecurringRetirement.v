(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One recurring immutable key on two fixed members. A generation stands for
   one exact receipt, not just its number. Only authenticated observations
   enter this model. A selected omission is not a readable copy. *)
Inductive custody := Pair | LeftOmitted | RightOmitted | Gone.
Record view := View { state : custody; generation : nat; live : bool }.
Inductive action := Retire (expected : nat) (on_left : bool)
                  | Install (next : nat) (left_verified right_verified : bool)
                  | Publish (expected : nat) | Release.

(* A step is a selected boundary, not a physical write. Retire requires
   authority to remove that exact birth; a split requires its witness.
   Release assumes the last reference and pin have actually gone. *)
Definition step v a :=
  let g := generation v in
  match a with
  | Retire expected on_left =>
      if live v || negb (expected =? g) then v else
      match state v, on_left with
      | Pair, true => View LeftOmitted g false
      | Pair, false => View RightOmitted g false
      | LeftOmitted, false | RightOmitted, true => View Gone g false
      | _, _ => v
      end
  | Install next l r =>
      match state v with
      | Gone => if (g <? next) && l && r then View Pair next false else v
      | _ => v
      end
  | Publish expected =>
      match state v with
      | Pair => if expected =? g then View Pair g true else v
      | _ => v
      end
  | Release => View (state v) g false
  end.
Definition safe v := live v = true -> state v = Pair.
Definition run := fold_left step.

Lemma one_step v a : safe v -> safe (step v a) /\ generation v <= generation (step v a).
Proof.
  destruct v as [s g b], a; unfold safe; cbn [step state generation live].
  - destruct b, (expected =? g), s, on_left; cbn; intuition (try discriminate; lia).
  - destruct s; cbn [state generation live]; try solve [intuition lia].
    destruct (g <? next) eqn:E, left_verified, right_verified; cbn;
      try apply Nat.ltb_lt in E; intuition (try discriminate; lia).
  - destruct s, (expected =? g); cbn; intuition lia.
  - intuition (try discriminate; lia).
Qed.

Theorem any_cut actions v : safe v ->
  safe (run actions v) /\ generation v <= generation (run actions v).
Proof.
  revert v. induction actions as [|a rest IH]; intros v H.
  - split; [exact H|apply Nat.le_refl].
  - destruct (one_step v a H) as [S G]. destruct (IH _ S) as [T L].
    split; [exact T|exact (Nat.le_trans _ _ _ G L)].
Qed.

(* Even after the new root releases the page again, an old quoted
   retirement cannot consume its replacement. A live bit alone fails. *)
Theorem stale_retirement_never_returns old next actions side : old < next ->
  let v := run actions (View Pair next false) in step v (Retire old side) = v.
Proof.
  intro H. pose proof (proj2 (any_cut actions (View Pair next false)
    ltac:(unfold safe; discriminate))) as G.
  cbn [generation] in G. intro v.
  assert (E : (old =? generation v) = false) by (apply Nat.eqb_neq; unfold v; lia).
  cbn [step]. rewrite E, Bool.orb_true_r. reflexivity.
Qed.

Example split_blocks_publication :
  run [Retire 7 true; Publish 7; Install 8 true true; Publish 8]
      (View Pair 7 false) = View LeftOmitted 7 false.
Proof. reflexivity. Qed.
Example finish_then_recreate :
  run [Retire 7 true; Retire 7 false; Install 8 true true; Publish 8; Retire 7 false]
      (View Pair 7 false) = View Pair 8 true.
Proof. reflexivity. Qed.
Example partial_recreation_does_not_publish :
  run [Install 8 true false; Publish 8] (View Gone 7 false) = View Gone 7 false.
Proof. reflexivity. Qed.

Print Assumptions any_cut.
Print Assumptions stale_retirement_never_returns.
