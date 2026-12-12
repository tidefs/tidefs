(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The raw planner supplies the exact checked costs. This models one
   serialization interval, after authority repair, including any required
   marker in the quote. Other owners cannot consume the observed tail. *)
Record frontier := { root : nat; queue : nat; tail : nat }.
Definition room (physical reserve held : nat) :=
  if held =? 0 then physical else physical - reserve - held.
Definition install (before : frontier) (next_root next_queue body selector reserve held : nat) :=
  if body + selector <=? room (tail before) reserve held
  then (true, {| root := next_root; queue := next_queue;
                  tail := tail before - (body + selector) |})
  else (false, before).

Theorem no_space_does_not_stage before next_root next_queue body selector reserve held :
  room (tail before) reserve held < body + selector ->
  install before next_root next_queue body selector reserve held = (false, before).
Proof. unfold install; intros H; apply Nat.leb_gt in H; now rewrite H. Qed.

Theorem successful_fallback_selects_both before next_root next_queue body selector reserve held :
  body + selector <= room (tail before) reserve held ->
  install before next_root next_queue body selector reserve held =
  (true, {| root := next_root; queue := next_queue;
           tail := tail before - (body + selector) |}).
Proof. unfold install; intros H; apply Nat.leb_le in H; now rewrite H. Qed.

Theorem occupied_credit_survives before next_root next_queue body selector reserve held :
  0 < held -> 0 < body + selector ->
  fst (install before next_root next_queue body selector reserve held) = true ->
  reserve + held <= tail (snd (install before next_root next_queue body selector reserve held)).
Proof.
  unfold install, room. intros Hheld Hcost.
  destruct (held =? 0) eqn:E; [apply Nat.eqb_eq in E; lia|].
  destruct (body + selector <=? tail before - reserve - held) eqn:F; simpl; try discriminate.
  apply Nat.leb_le in F; lia.
Qed.

(* A selecting metadata append may still pass at Data exhaustion, provided
   no admitted payload competes for it and the exact batch physically fits. *)
Example empty_claim_can_select_inside_reserve :
  fst (install {|root:=1;queue:=1;tail:=16|} 2 2 5 2 16 0) = true.
Proof. reflexivity. Qed.

(* A relocation carries the currently selected pair. It provides only
   another append frontier, and no authority to select a filesystem root.
   Uncertainty leaves the owner fenced and cannot enter the publisher. *)
Inductive relocation := Unchanged | Carried (observed : nat) | Uncertain.
Definition fallback_after_move before next_root next_queue body selector reserve held m :=
  match m with
  | Unchanged => Some (install before next_root next_queue body selector reserve held)
  | Carried observed =>
      Some (install {| root := root before; queue := queue before; tail := observed |}
            next_root next_queue body selector reserve held)
  | Uncertain => None
  end.

Theorem carried_no_fit_keeps_the_selected_pair before nr nq body selector reserve held available :
  room available reserve held < body + selector ->
  fallback_after_move before nr nq body selector reserve held (Carried available) =
  Some (false, {| root := root before; queue := queue before; tail := available |}).
Proof. simpl. intros H. now rewrite no_space_does_not_stage. Qed.

Theorem carried_publishes_only_the_repriced_pair before nr nq body selector reserve held available :
  body + selector <= room available reserve held ->
  fallback_after_move before nr nq body selector reserve held (Carried available) =
  Some (true, {| root := nr; queue := nq; tail := available - (body + selector) |}).
Proof. simpl. intros H. now rewrite successful_fallback_selects_both. Qed.

Theorem uncertain_move_stops_before_publisher before nr nq body selector reserve held :
  fallback_after_move before nr nq body selector reserve held Uncertain = None.
Proof. reflexivity. Qed.
