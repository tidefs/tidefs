(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder Reservations WriterWait CommittedWrite.
Import ListNotations.
(* A committed queue entry with blockers. Ticket identity is the committed
   slot; who is the authenticated principal, not the peer's asserted ID. *)
Definition closed r := Row (owner r) (issued r) true.
Definition mark_all b := Book (last b) (map closed (rows b)).
Record queue := Queue { reservations:book; waiter:option (nat*nat) }.
Definition enqueue b who t := Queue (mark_all b) (Some (who,t)).
Definition cancel q who t := match waiter q with
 | Some (w,s) => if (w =? who) && (s =? t) then Queue (reservations q) None else q
 | None=>q end.
Theorem queue_closes_every_row b w t r : In r (rows b) ->
 In (Row (owner r) (issued r) true) (rows (reservations (enqueue b w t))).
Proof. intro I. apply (in_map closed) in I. exact I. Qed.
Theorem queue_stops_committed_writes b w t h g :
 writer_open (reservations (enqueue b w t)) h g=false.
Proof. unfold writer_open,enqueue,mark_all; simpl. induction (rows b) as [|r rs IH]; simpl; auto.
 now rewrite andb_false_r. Qed.
Theorem cancel_is_owner_and_ticket_bound q w t : waiter q<>None -> waiter (cancel q w t)=None -> waiter q=Some (w,t).
Proof. destruct q as [b [[a n]|]]; simpl; try congruence. unfold cancel; simpl.
 destruct (_ && _) eqn:E; simpl; [|congruence]. apply andb_true_iff in E as [A B]. apply Nat.eqb_eq in A. apply Nat.eqb_eq in B. now subst. Qed.
Theorem cancel_preserves_all_recalls q w t : reservations (cancel q w t)=reservations q.
Proof. unfold cancel. destruct (waiter q) as [[a n]|]; auto. destruct (_ && _); reflexivity. Qed.
Theorem queued_writer_still_needs_each_release b w t h g es : holds b h g ->
 Forall (fun e => ~discards h g e) es ->
 let after := fold_left (waiting_step w) es (reservations (enqueue b w t)) in
 holds after h g /\ activate after w = after.
Proof. intros (r & I & W & G) H. apply writer_waits_for_each_committed_return; auto.
 exists (closed r); split; [now apply in_map|split;assumption]. Qed.
