(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* The floor prevents prepared symlink content from being reused as a
   different inode after reopen. Refusal here is specifically a read-only
   placement plan with no media effects, not an errno from a started put. *)
Inductive Attempt := NoPlacement | AppendFailed | BarrierFailed | Durable.
Record Owner := { floor : nat; fenced : bool }.
Definition finish (s : Owner) (new_floor : nat) (a : Attempt) :=
  match a with
  | NoPlacement => s
  | AppendFailed | BarrierFailed => {| floor := floor s; fenced := true |}
  | Durable => {| floor := new_floor; fenced := fenced s |}
  end.
Definition selectable a (old new : nat) :=
  match a with
  | NoPlacement => [old]
  | AppendFailed | BarrierFailed => [old; new]
  | Durable => [new]
  end.
Definition may_prepare a := match a with Durable => true | _ => false end.

Theorem no_placement_preserves_owner_and_floor s goal :
  finish s goal NoPlacement = s /\ selectable NoPlacement (floor s) goal = [floor s] /\
  may_prepare NoPlacement = false.
Proof. repeat split; reflexivity. Qed.

Theorem possible_append_never_authorizes_prepare s goal a :
  a = AppendFailed \/ a = BarrierFailed ->
  fenced (finish s goal a) = true /\ floor (finish s goal a) = floor s /\
  may_prepare a = false.
Proof. intros H. destruct H as [E | E]; subst a; repeat split; reflexivity. Qed.

Theorem durable_floor_is_the_only_successor s goal a :
  may_prepare a = true -> floor (finish s goal a) = goal /\
  selectable a (floor s) goal = [goal].
Proof. destruct a; try discriminate. auto. Qed.
