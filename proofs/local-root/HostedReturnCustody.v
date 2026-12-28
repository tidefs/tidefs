(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive Witness := Current | Pending | Excluded.
Inductive Action := Drain | Hold | Reject | Advance.
Definition next (driver_live : bool) (live_joiners : nat) (w : Witness) : Action :=
  if driver_live || negb (live_joiners =? 0) then
    match w with Current => Advance | Pending => Hold | Excluded => Reject end
  else Drain.

Theorem no_new_leg_without_reply w : next false 0 w = Drain.
Proof. reflexivity. Qed.
Theorem expired_origin_keeps_live_waiter n : next false (S n) Pending = Hold.
Proof. reflexivity. Qed.
Theorem exclusion_is_not_contention n : next true n Excluded = Reject.
Proof. reflexivity. Qed.

Definition within (used cost limit : nat) := used + cost <=? limit.
Theorem protected_return shared reserve request : request <= reserve ->
  within shared request (shared + reserve) = true.
Proof. intros H. apply Nat.leb_le, Nat.add_le_mono_l, H. Qed.

Definition submit ports effective_cap (_running : nat) := S ports <=? effective_cap.
Theorem execution_does_not_consume_port ports cap a b :
  submit ports cap a = submit ports cap b.
Proof. reflexivity. Qed.
