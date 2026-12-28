(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Record Gang := { width : nat; active : nat; paid : bool; retiring : bool }.
Definition assign (g : Gang) : option Gang :=
  if paid g && negb (retiring g) && (active g <? width g) then
    Some {| width := width g; active := S (active g); paid := true; retiring := false |}
  else None.
Definition terminal (g : Gang) : Gang :=
  {| width := width g; active := pred (active g); paid := paid g; retiring := retiring g |}.
Definition joinable (g : Gang) := retiring g && (active g =? 0).

Theorem assignment_respects_width g next : assign g = Some next -> active next <= width next.
Proof.
  unfold assign. destruct (paid g && negb (retiring g)) eqn:H; simpl; try discriminate.
  destruct (active g <? width g) eqn:E; try discriminate.
  intros Hnext. inversion Hnext; subst; simpl. now apply Nat.ltb_lt in E.
Qed.
Theorem terminal_preserves_debit g : paid (terminal g) = paid g.
Proof. reflexivity. Qed.
Theorem busy_is_not_joinable width busy paid retiring :
  joinable {| width := width; active := S busy; paid := paid; retiring := retiring |} = false.
Proof. destruct retiring; reflexivity. Qed.
Theorem retiring_gets_no_work width active paid :
  assign {| width := width; active := active; paid := paid; retiring := true |} = None.
Proof. destruct paid; reflexivity. Qed.
Theorem returned_seat_reused_without_new_debit :
  assign (terminal {| width := 1; active := 1; paid := true; retiring := false |}) =
  Some {| width := 1; active := 1; paid := true; retiring := false |}.
Proof. reflexivity. Qed.
