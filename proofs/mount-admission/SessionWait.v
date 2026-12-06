(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Lists.List.
Require Import InitReply.
Import ListNotations.

(* A waiter observes under the latch mutex. Exit carries its actual cause;
   a timeout is local to the caller, not an event that changes the latch. *)
Section Latch.
Variable cause:Type.
Inductive notice := Receipt | Exit (why:cause).
Definition latch := option notice.
Definition install (s:latch) (n:notice) : latch * bool :=
  match s with None=>(Some n,true) | Some _=>(s,false) end.
Inductive answer := Sleep | TimedOut | Initialized | Stopped (why:cause).
Definition observe (s:latch) expired := match s with
| None=>if expired:bool then TimedOut else Sleep
| Some Receipt=>Initialized | Some (Exit why)=>Stopped why end.
Definition after s ns := fold_left (fun v n=>fst (install v n)) ns s.
Lemma settled n ns : after (Some n) ns=Some n.
Proof. induction ns; [reflexivity|exact IHns]. Qed.
Theorem first_notice ns : after None ns=hd_error ns.
Proof. destruct ns; [reflexivity|apply settled]. Qed.
Theorem true_timeout ns deadline : observe (after None ns) deadline=TimedOut <-> ns=[] /\ deadline=true.
Proof. rewrite first_notice. destruct ns as [|[|e] t],deadline; cbn; intuition congruence. Qed.
Theorem exited_waiters e ns d : observe (after None (Exit e::ns)) d=Stopped e.
Proof. now rewrite first_notice. Qed.
Theorem receipt_preserved ns d : observe (after None (Receipt::ns)) d=Initialized.
Proof. now rewrite first_notice. Qed.
Theorem notify_exact s n : snd (install s n)=true <-> s=None.
Proof. destruct s; simpl; intuition congruence. Qed.
(* The Rust emitter needs only the installation bit; it moves the actual
   notice, not the sample payload used to evaluate that bit. *)
Theorem install_refines_store s n probe : install s n =
  if snd (install s probe) then (Some n,true) else (s,false).
Proof. now destruct s. Qed.
(* Reply proposals/refusals are not wakeups. A failed write is reported by
   the session worker when it exits. No real-time or scheduler bound here. *)
Definition from_reply r full : list notice := match finish r full with Announce=>[Receipt] | _=>[] end.
Theorem announce_origin r n w : from_reply r (complete n w)=[Receipt] <-> r=Accepted /\ w=Some n.
Proof. rewrite <- announcement_exact. unfold from_reply; destruct (finish r (complete n w)); intuition congruence. Qed.
End Latch.
