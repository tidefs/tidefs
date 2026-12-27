(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Bool.
Import ListNotations.

Inductive state := Owner | Reserved | Readback | FirstChoice | Selected | Joined | Fenced.
Inductive step : state -> state -> Prop :=
| reserve : step Owner Reserved
| stage_and_verify : step Reserved Readback
| write_first : step Readback FirstChoice
| write_mate : step FirstChoice Selected
| adopt : step Selected Joined
| safe_refusal : step Reserved Owner
| abandon s : step s Fenced.

Definition writer_allowed s := match s with Owner | Joined => true | _ => false end.
Definition may_use_new_frontier s := match s with Joined => true | _ => false end.
Definition may_acquire_read s := writer_allowed s.
Definition disjoint (a b : list nat) := forall v, In v a -> ~ In v b.

Theorem no_new_frontier_before_join s : may_use_new_frontier s = true -> s = Joined.
Proof. destruct s; cbn; congruence. Qed.
Theorem no_read_or_writer_through_stage s :
  In s [Reserved; Readback; FirstChoice; Selected] ->
  may_acquire_read s = false /\ writer_allowed s = false.
Proof. destruct s; simpl; intuition discriminate. Qed.
Theorem no_selection_without_readback s : step s FirstChoice -> s = Readback.
Proof. intro H. inversion H. reflexivity. Qed.
Theorem no_adoption_before_mate s : step s Joined -> s = Selected.
Proof. intro H. inversion H. reflexivity. Qed.
Theorem staging_preserves_predecessor (old new : nat -> nat) retained staging :
  disjoint retained staging ->
  (forall v, ~ In v staging -> old v = new v) ->
  forall v, In v retained -> old v = new v.
Proof. intros Hdis Hwrite v Hin. apply Hwrite, Hdis, Hin. Qed.
Print Assumptions no_new_frontier_before_join.
Print Assumptions no_read_or_writer_through_stage.
Print Assumptions no_selection_without_readback.
Print Assumptions no_adoption_before_mate.
Print Assumptions staging_preserves_predecessor.
