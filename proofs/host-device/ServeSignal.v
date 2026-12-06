(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
(* A hangup contains neither a requested geometry nor device authority.
   The signal interpreter can only log a refusal, latch shutdown, wake its
   own waiter, or do nothing. Device I/O is not one of its effects. *)
Inductive event := Hangup | Terminate | Interrupt | Wake.
Inductive action := RefuseResize | RequestShutdown | FinishWaiter | Ignore.
Definition choose e (finishing:bool) := match e with Hangup=>RefuseResize
 | Terminate|Interrupt=>RequestShutdown | Wake=>if finishing then FinishWaiter else Ignore end.
Record state := S { disk:nat; capacity:nat; peers:list(nat*nat); stopping:bool; waiting:bool }.
Definition step s e finishing := match choose e finishing with
 | RequestShutdown=>S (disk s) (capacity s) (peers s) true (waiting s)
 | FinishWaiter=>S (disk s) (capacity s) (peers s) (stopping s) false
 | _=>s end.
Theorem hangup_no_effect s f : step s Hangup f=s. Proof. reflexivity. Qed.
Theorem external_wake_no_effect s : step s Wake false=s. Proof. reflexivity. Qed.
Theorem waiter_finish_only e f : choose e f=FinishWaiter <-> e=Wake /\ f=true.
Proof. destruct e,f;cbn;intuition congruence. Qed.
Theorem shutdown_latches s e f : stopping (step s e f) =
 (stopping s || match e with Terminate | Interrupt => true | _ => false end).
Proof. destruct s as [i c p b w],e,f,b;reflexivity. Qed.
Theorem signal_trace_preserves_devices xs s : let after:=fold_left (fun s x=>step s (fst x) (snd x)) xs s in
 (disk after,capacity after,peers after)=(disk s,capacity s,peers s).
Proof. revert s;induction xs as [|[e f] xs IH];intros;cbn;[reflexivity|rewrite IH;destruct e,f;reflexivity]. Qed.
