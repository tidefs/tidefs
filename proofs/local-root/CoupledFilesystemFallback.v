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
