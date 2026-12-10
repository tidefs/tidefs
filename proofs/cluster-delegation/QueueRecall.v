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

(* Principal abstracts the exact TLS leaf and holder scope, including its
   incarnation. A confirmed request is an applied recall, not a local drain
   or the submission of a return. A lost reply can hide a committed recall. *)
Definition planned_recall b caller target g majority report : book * bool :=
 if majority && (caller =? target) && existsb (exact target g) (rows b)
 then (start_recall b target g, report) else (b, false).

Theorem planned_confirmation_needs_exact_live_grant b c h g majority report :
 snd (planned_recall b c h g majority report) = true ->
 majority = true /\ c = h /\ holds b h g.
Proof.
 unfold planned_recall. destruct (_ && _) eqn:E; [|discriminate]. intros _.
 apply andb_true_iff in E as [A B]. apply andb_true_iff in A as [M C].
 apply Nat.eqb_eq in C. apply existsb_exists in B as (r & I & R).
 unfold exact in R. apply andb_true_iff in R as [W G].
 apply Nat.eqb_eq in W,G. repeat split; auto. now exists r.
Qed.

Theorem planned_recall_preserves_every_blocker b c h g majority report w s :
 holds b w s -> holds (fst (planned_recall b c h g majority report)) w s.
Proof.
 unfold planned_recall. destruct (_ && _); simpl; auto.
 intros (r & I & W & G). exists (mark h g r). split; [now apply in_map|].
 unfold mark. now destruct (exact h g r).
Qed.

Theorem planned_recall_never_closes_another_grant b c h g majority report r :
 In r (rows b) -> exact h g r = false ->
 In r (rows (fst (planned_recall b c h g majority report))).
Proof.
 intros I E. unfold planned_recall. destruct (_ && _); simpl; auto.
 apply in_map_iff. exists r; split; auto. unfold mark. now rewrite E.
Qed.

(* One authenticated queue sequence, projected out of the committed ledger.
   Fresh means admissible next sequence, not arbitrary absent history. Other
   sequences cannot reset this projection: once superseded it stays Past.
   Issued is historical serial information, not an offer. *)
Inductive queue_phase := Fresh | Pending (t:nat) | Issued (g:nat) | Abandoned | Past.
Inductive queue_event := Submit (blocked:bool) (slot:nat) | Withdraw | Supersede.
Definition queue_step p e := match p,e with
 | Fresh,Submit true t => Pending t | Fresh,Submit false g => Issued g
 | Pending _,Submit false g => Issued g
 | Fresh,Withdraw | Pending _,Withdraw => Abandoned
 | Issued _,Supersede | Abandoned,Supersede => Past
 | _,_ => p end.
Definition retired_attempt p := p=Abandoned \/ p=Past.
Theorem withdrawn_queue_never_issues_again p es : queue_step p Withdraw=Abandoned ->
 retired_attempt (fold_left queue_step es (queue_step p Withdraw)).
Proof. intro H. rewrite H. assert (forall x,retired_attempt x ->
 retired_attempt (fold_left queue_step es x)) as R.
 { induction es as [|e es IH]; simpl; auto. intros x [->| ->]; apply IH;
   destruct e; unfold retired_attempt; simpl; auto. }
 apply R. now left. Qed.
Theorem withdrawal_after_issue_identifies_same_grant p g :
 queue_step p Withdraw = Issued g <-> p=Issued g.
Proof. destruct p; simpl; intuition congruence. Qed.

(* The launcher admits the kernel attachment only from a grant reply while
   still waiting. On stop it performs withdrawal; an issued serial learned
   by withdrawal is used only to return an unused grant. A missing reply
   authorizes nothing, even when a queue or activation committed. *)
Inductive launcher_reply := LiveOffer (g:nat) | WaitingTicket | Refused |
                            Withdrawn | HistoricalSerial (g:nat) | Missing.
Definition attach_after_response stopping reply :=
 match stopping,reply with false,LiveOffer g => Some g | _,_ => None end.
Theorem handoff_attachment_needs_live_offer stopping reply grant :
 attach_after_response stopping reply = Some grant ->
 stopping=false /\ reply=LiveOffer grant.
Proof. destruct stopping,reply; simpl; try discriminate. intros [= <-]; auto. Qed.
Theorem handoff_withdrawal_cannot_attach stopping phase historical :
 queue_step phase Withdraw = Issued historical ->
 phase = Issued historical /\ attach_after_response stopping (HistoricalSerial historical) = None.
Proof. intro H. split; [now apply withdrawal_after_issue_identifies_same_grant|now destruct stopping]. Qed.
