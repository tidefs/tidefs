(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive waiter := Parked (handle : nat) | Dispatched | Canceled.
Inductive dependency := Busy | Idle | Uncertain.

(* Completion of the old ticket only prompts admission of the original
   handle against the current owner. It does not complete the barrier. *)
Definition admit w d (live : nat) :=
  match w, d with
  | Parked original, Idle => if live =? original then Dispatched else Canceled
  | Parked _, Uncertain => Canceled
  | _, _ => w
  end.

Definition cancel w :=
  match w with Parked _ => Canceled | other => other end.

Definition acknowledged w (barrier_ok : bool) :=
  match w with Dispatched => barrier_ok | _ => false end.

Theorem no_reply_while_busy handle live result :
  acknowledged (admit (Parked handle) Busy live) result = false.
Proof. reflexivity. Qed.

Theorem cancelled_waiter_cannot_dispatch handle d live :
  admit (cancel (Parked handle)) d live = Canceled.
Proof. reflexivity. Qed.

Theorem success_requires_current_handle_and_existing_barrier handle d live result :
  acknowledged (admit (Parked handle) d live) result = true ->
  d = Idle /\ live = handle /\ result = true.
Proof.
  destruct d; cbn; try discriminate.
  destruct (live =? handle) eqn:E; cbn; try discriminate.
  apply Nat.eqb_eq in E. auto.
Qed.
Print Assumptions success_requires_current_handle_and_existing_barrier.
