(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* One grain from a collected free transition. A transport slot can stop
   polling without retiring the grain or proving kernel release. *)
Inductive State := Selected | Free | Reserved | Issued | Unknown.
Inductive Step : bool -> State -> State -> Prop :=
| SelectedFree : Step false Selected Free
| TakeFree : Step false Free Reserved
| RefusedBeforePost : Step false Reserved Free
| Post : Step false Reserved Issued
| Terminal : Step false Issued Free
| LoseStatus : Step false Issued Unknown
| FencedImport : Step true Unknown Free.

Definition allocatable (s : State) := match s with Free => true | _ => false end.
Definition may_reach_member (s : State) :=
  match s with Issued | Unknown => true | _ => false end.

Theorem no_reuse_with_possible_trim s :
  may_reach_member s = true -> allocatable s = false.
Proof. destruct s; simpl; congruence. Qed.

Theorem unknown_requires_fenced_import f s : Step f Unknown s -> f = true /\ s = Free.
Proof. intros H; inversion H; auto. Qed.

Theorem can_post_only_from_reserved f s : Step f s Issued -> s = Reserved.
Proof. intros H; inversion H; reflexivity. Qed.

Theorem hold_leaves_foreground_room n : 1 < n -> 0 < Nat.pred n.
Proof. destruct n; simpl; lia. Qed.
