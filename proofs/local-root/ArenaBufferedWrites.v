(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* An isolated open group of two disjoint grants, one frozen cut and
   one selector. Exact placement and selector evidence are premises. *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Inductive Phase := Open | Sealed | Committed | Fenced.
Inductive Request := Ordinary | Synchronous | Barrier.
Record Group := { phase : Phase; placed : list nat }.
Definition reply req group : bool :=
  match phase group, req with
  | Sealed, Ordinary | Open, Ordinary => negb (Nat.eqb (length (placed group)) 0)
  | Committed, _ => true
  | _, _ => false
  end.
Inductive Advance : Group -> Group -> Prop :=
| place gs n : length gs < 2 -> ~ In n gs ->
    Advance {| phase := Open; placed := gs |} {| phase := Open; placed := n :: gs |}
| freeze gs : Advance {| phase := Open; placed := gs |} {| phase := Sealed; placed := gs |}
| select gs : Advance {| phase := Sealed; placed := gs |} {| phase := Committed; placed := gs |}
| fail gs : Advance {| phase := Sealed; placed := gs |} {| phase := Fenced; placed := gs |}.
Definition recover prior frozen selected := if selected : bool then frozen else (prior : list nat).

Theorem one_and_two_groups_fit : forall old next,
  length (placed old) <= 2 -> Advance old next -> length (placed next) <= 2.
Proof. intros old next H Hstep; destruct Hstep; simpl in *; lia. Qed.

Theorem closed_cut_does_not_recruit : forall old next,
  phase old = Sealed -> Advance old next -> placed old = placed next.
Proof. intros old next H Hstep; destruct Hstep; simpl in H; reflexivity || discriminate. Qed.

Theorem durable_reply_needs_selection : forall p gs req,
  req <> Ordinary -> reply req {| phase := p; placed := gs |} = true -> p = Committed.
Proof. intros [] gs [] H R; try reflexivity; try discriminate; congruence. Qed.

Theorem preselection_recovery_does_not_use_ordinary_replies : forall prior gs,
  recover prior gs false = prior /\ recover prior gs true = gs.
Proof. auto. Qed.
