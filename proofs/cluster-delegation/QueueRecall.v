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
(* The stopped-writer command can only remove an exact pending ticket with
   the enrolled credential and a fresh majority. Replay may report a prior
   cancellation of the same ticket; it does not change any reservations. *)
Definition recover_ticket q w t enrolled majority :=
 if enrolled && majority then cancel q w t else q.

Theorem ticket_recovery_removes_only_exact_pending q w t enrolled majority :
 waiter q <> None -> waiter (recover_ticket q w t enrolled majority) = None ->
 enrolled = true /\ majority = true /\ waiter q = Some (w,t).
Proof.
 intros H R. unfold recover_ticket in R.
 destruct (enrolled && majority) eqn:E; [|congruence].
 apply andb_true_iff in E as [A B]. repeat split; auto.
 now apply cancel_is_owner_and_ticket_bound in R.
Qed.

Theorem ticket_recovery_preserves_grants q w t enrolled majority :
 reservations (recover_ticket q w t enrolled majority) = reservations q.
Proof. unfold recover_ticket. destruct (_ && _); auto using cancel_preserves_all_recalls. Qed.

Theorem ticket_recovery_without_pending_is_inert q w t enrolled majority :
 waiter q = None -> recover_ticket q w t enrolled majority = q.
Proof. intro H. unfold recover_ticket, cancel. now rewrite H; destruct (_ && _). Qed.

(* A rejected stdout receipt is a delivery failure, not an undo. With
   no intervening enqueue, retrying the exact cancelled ticket is inert. *)
Definition cancellation_output (ticket : nat) (delivered : bool) :=
  (if delivered then 0 else 1, ticket).

Theorem failed_ticket_output_preserves_cancellation q w t :
  waiter q = Some (w,t) ->
  let after := recover_ticket q w t true true in
  cancellation_output t false = (1,t) /\ waiter after = None /\
  reservations after = reservations q /\ recover_ticket after w t true true = after.
Proof.
  intro W.
  assert (E: waiter (recover_ticket q w t true true) = None).
  { unfold recover_ticket, cancel. rewrite W. simpl. now rewrite !Nat.eqb_refl. }
  repeat split; auto using ticket_recovery_preserves_grants,
                           ticket_recovery_without_pending_is_inert.
Qed.

Print Assumptions failed_ticket_output_preserves_cancellation.

(* The scope abstracts the exact enrolled leaf and holder incarnation.
   No read quorum is unknown; a confirmed view may lack an own ticket. *)
Definition inspect_ticket (q : queue) (scope : option nat) (majority : bool) : option (option nat) :=
 if majority then Some (match scope, waiter q with
                        | Some caller, Some (owner, t) => if owner =? caller then Some t else None
                        | _, _ => None end)
 else None.

Theorem own_ticket_status_is_exact q caller majority ticket :
 inspect_ticket q caller majority = Some (Some ticket) ->
 exists owner, caller = Some owner /\ waiter q = Some (owner, ticket) /\ majority = true.
Proof.
 destruct majority; [|discriminate].
 destruct caller as [w|]; [|discriminate].
 unfold inspect_ticket; destruct (waiter q) as [[a t]|] eqn:W; [|discriminate].
 destruct (a =? w) eqn:E; [|discriminate].
 apply Nat.eqb_eq in E. intros H. inversion H. subst. now exists w.
Qed.

Theorem own_ticket_status_without_barrier_is_unknown q caller :
 inspect_ticket q caller false = None.
Proof. reflexivity. Qed.

(* The canonical block acquisition stream authenticates the current direct
   TLS leaf and checks the sealed roster. A same-key reissue resolves to
   the original writer, never to a new enrollment. *)
Inductive recovery_call := InspectOwnTicket | CancelExactTicket | OtherHolderCall.
Definition ticket_reissue_admitted op current_direct same_writer sealed : bool :=
 match op with
 | InspectOwnTicket | CancelExactTicket => current_direct && same_writer && sealed
 | OtherHolderCall => false
 end.

Theorem ticket_reissue_never_admits_other_holder_calls tls identity sealed :
 ticket_reissue_admitted OtherHolderCall tls identity sealed = false.
Proof. reflexivity. Qed.

Theorem expiry_recovery_removes_only_original_pending q w t tls identity sealed majority :
 waiter q <> None ->
 waiter (recover_ticket q w t (ticket_reissue_admitted CancelExactTicket tls identity sealed) majority) = None ->
 tls = true /\ identity = true /\ sealed = true /\ majority = true /\ waiter q = Some (w,t).
Proof.
 intros H R. apply ticket_recovery_removes_only_exact_pending in R as (A & M & T); auto.
 simpl in A. apply andb_true_iff in A as (TI & S).
 apply andb_true_iff in TI as (E & I). auto.
Qed.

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

(* Losing the CLI receipt neither withdraws a committed recall nor
   discharges the reservation that blocks a successor. *)
Theorem recall_output_failure_keeps_successor_waiting b h g successor :
  existsb (exact h g) (rows b) = true -> holds b h g ->
  let after := fst (planned_recall b h h g true false) in
  after = fst (planned_recall b h h g true true) /\
  after = start_recall b h g /\ holds after h g /\ activate after successor = after.
Proof.
  intros E H.
  assert (Kept := planned_recall_preserves_every_blocker b h h g true false h g H).
  unfold planned_recall in *. simpl in *. rewrite Nat.eqb_refl, E in *. simpl in *.
  repeat split; auto. exact (holding_blocks _ h g successor Kept).
Qed.

Print Assumptions recall_output_failure_keeps_successor_waiting.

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

(* None is a failed local signal check. As with a stop signal, the
   acquired serial can only go to return, never to the carrier. *)
Definition final_handoff (signal : option bool) (grant : nat) :=
  match signal with
  | Some false => (Some grant, None)
  | _ => (None, Some grant)
  end.

Theorem failed_signal_check_returns_only_unused_grant grant :
  final_handoff None grant = (None, Some grant).
Proof. reflexivity. Qed.

Theorem final_handoff_attach_requires_clear_check signal grant :
  fst (final_handoff signal grant) = Some grant <-> signal = Some false.
Proof. destruct signal as [[|]|]; simpl; intuition congruence. Qed.

(* One exact sequence at the leader. A failed route may have reached
   the commit point (true) or not (false). Start after the last competing
   event: activation before withdrawal gives Issued, not Abandoned. *)
Fixpoint missed_withdrawals (p:queue_phase) (misses:list bool) :=
  match misses with
  | [] => p
  | committed :: rest =>
      missed_withdrawals (if committed then queue_step p Withdraw else p) rest
  end.
Theorem retry_withdrawal_exact p misses :
  queue_step (missed_withdrawals p misses) Withdraw = queue_step p Withdraw.
Proof.
  revert p. induction misses as [|committed rest IH]; intro p; simpl; auto.
  rewrite IH. now destruct committed, p.
Qed.

(* Only a confirmed decision can retire the ticket or identify a serial
   for return. A deadline or a terminal transport error is not a reply. *)
Definition withdrawal_report p misses (confirmed:bool) :=
  if confirmed then
    match queue_step (missed_withdrawals p misses) Withdraw with
    | Abandoned => Withdrawn
    | Issued g => HistoricalSerial g
    | _ => Refused
    end
  else Missing.
Theorem withdrawal_retry_never_offers p misses confirmed stopping :
  attach_after_response stopping (withdrawal_report p misses confirmed) = None /\
  (confirmed = false -> withdrawal_report p misses confirmed = Missing) /\
  (forall g, withdrawal_report p misses confirmed = HistoricalSerial g ->
             confirmed = true /\ p = Issued g).
Proof.
  unfold withdrawal_report. rewrite retry_withdrawal_exact.
  destruct confirmed, p, stopping; simpl; intuition congruence.
Qed.

(* A stopped FUSE waiter can present only its original queue sequence.
   The arm and the exclusive lock come from the original node; quorum and
   enrollment are checked by the existing withdrawal exchange. The result
   is not an acquisition reply, even when activation raced withdrawal. *)
Definition stopped_queue_report queued_arm exclusive enrolled majority phase lost :=
  withdrawal_report phase lost (queued_arm && exclusive && enrolled && majority).

Theorem stopped_queue_report_withdrawn queued exclusive enrolled majority phase lost :
  stopped_queue_report queued exclusive enrolled majority phase lost = Withdrawn ->
  queued = true /\ exclusive = true /\ enrolled = true /\ majority = true /\
  queue_step phase Withdraw = Abandoned.
Proof.
  unfold stopped_queue_report, withdrawal_report. rewrite retry_withdrawal_exact.
  destruct queued, exclusive, enrolled, majority, phase; simpl; intuition congruence.
Qed.

Theorem stopped_queue_report_serial queued exclusive enrolled majority phase lost g :
  stopped_queue_report queued exclusive enrolled majority phase lost = HistoricalSerial g ->
  queued = true /\ exclusive = true /\ enrolled = true /\ majority = true /\ phase = Issued g.
Proof.
  unfold stopped_queue_report, withdrawal_report. rewrite retry_withdrawal_exact.
  destruct queued, exclusive, enrolled, majority, phase; simpl; intuition congruence.
Qed.

Theorem stopped_queue_report_cannot_attach queued exclusive enrolled majority phase lost stopping :
  attach_after_response stopping
    (stopped_queue_report queued exclusive enrolled majority phase lost) = None.
Proof. unfold stopped_queue_report. apply withdrawal_retry_never_offers. Qed.

(* The launcher still owns the same attempt when the progress write
   returns, including when it returns an error. Neither result is a vote
   or permission to attach. *)
Inductive progress_result := Printed | OutputError.
Definition after_ticket (ticket:nat) (result:progress_result) (stopping:bool) :=
  let phase := Pending ticket in
  match result with
  | Printed | OutputError => if stopping then queue_step phase Withdraw else phase
  end.
Theorem ticket_output_preserves_attempt ticket result stopping :
  attach_after_response stopping WaitingTicket = None /\
  (stopping = false -> after_ticket ticket result stopping = Pending ticket) /\
  (stopping = true -> after_ticket ticket result stopping = Abandoned).
Proof. destruct result, stopping; simpl; intuition discriminate. Qed.

(* The launcher gets one nonblocking transfer attempt. Staging failure
   or no pipe space drops the message, not the queue attempt. Assume the
   kernel returns from the nonblocking operation; no waiting for a reader. *)
Definition pipe_progress (staged room : bool) :=
  if staged && room then Printed else OutputError.
Theorem full_pipe_cannot_prevent_withdrawal ticket staged events :
  let phase := after_ticket ticket (pipe_progress staged false) true in
  phase = Abandoned /\ retired_attempt (fold_left queue_step events phase).
Proof.
  cbn. destruct staged; simpl; split; try reflexivity;
    exact (withdrawn_queue_never_issues_again (Pending ticket) events eq_refl).
Qed.

(* One sealed holder incarnation. Keep its blockers and its first committed
   retirement index. The retirement itself cannot change either blocker. *)
Record holder_admission := HolderAdmission {
  holder_granted : bool;
  holder_queued : bool;
  holder_retired_at : option nat
}.

Definition retire_holder (barrier exact_identity : bool) (index : nat)
    (s : holder_admission) : holder_admission * option nat :=
  if barrier && exact_identity then
    match holder_retired_at s with
    | Some previous => (s, Some previous)
    | None =>
      if holder_granted s || holder_queued s then (s, None)
      else (HolderAdmission false false (Some index), Some index)
    end
  else (s, None).

Definition holder_may_acquire (s : holder_admission) :=
  match holder_retired_at s with None => true | Some _ => false end.

Theorem retirement_needs_authority barrier exact index s next receipt :
  retire_holder barrier exact index s = (next, Some receipt) ->
  barrier = true /\ exact = true.
Proof.
  unfold retire_holder. destruct (barrier && exact) eqn:E; try discriminate.
  now apply andb_true_iff in E.
Qed.

Theorem retirement_never_releases_blockers barrier exact index s :
  holder_granted (fst (retire_holder barrier exact index s)) = holder_granted s /\
  holder_queued (fst (retire_holder barrier exact index s)) = holder_queued s.
Proof.
  destruct s as [granted queued prior]. unfold retire_holder. simpl.
  destruct (barrier && exact), prior, granted, queued; simpl; auto.
Qed.

Theorem retirement_receipt_precludes_new_grant barrier exact index s next receipt :
  retire_holder barrier exact index s = (next, Some receipt) ->
  holder_may_acquire next = false /\ holder_retired_at next = Some receipt.
Proof.
  unfold retire_holder. destruct (barrier && exact); try discriminate.
  destruct (holder_retired_at s) eqn:E.
  - intros H. inversion H; subst. unfold holder_may_acquire. now rewrite E.
  - destruct (holder_granted s || holder_queued s); try discriminate.
    intros H. inversion H. auto.
Qed.

Theorem exact_retirement_retry_returns_first_receipt next index receipt :
  holder_retired_at next = Some receipt ->
  retire_holder true true index next = (next, Some receipt).
Proof. intros E. unfold retire_holder. simpl. now rewrite E. Qed.

(* The receipt is written after retirement, without mutating admission. *)
Definition retirement_output (delivered : bool) (receipt : nat) : nat * nat :=
  (if delivered then 0 else 1, receipt).

Theorem failed_retirement_output_preserves_receipt s index next receipt retry_index :
  retire_holder true true index s = (next, Some receipt) ->
  retirement_output false receipt = (1, receipt) /\
  holder_may_acquire next = false /\
  retire_holder true true retry_index next = (next, Some receipt).
Proof.
  intro R. apply retirement_receipt_precludes_new_grant in R as [Denied Saved].
  repeat split; auto using exact_retirement_retry_returns_first_receipt.
Qed.

Print Assumptions failed_retirement_output_preserves_receipt.

(* One committed reservation projection. An index is never reused; a fresh
   quorum read can report the projection but does not reserve anything. *)
Record maintenance_state := Maintenance {
  maintenance_granted : bool;
  maintenance_queued : bool;
  maintenance_hold : option nat;
  maintenance_revision : nat
}.

Definition maintenance_enter (operator : bool) (expected index : nat)
    (s : maintenance_state) : maintenance_state :=
  if operator && (expected =? maintenance_revision s) then
    match maintenance_hold s with
    | Some _ => s
    | None => if maintenance_granted s || maintenance_queued s then s
              else Maintenance false false (Some index) (maintenance_revision s)
    end
  else s.

Definition maintenance_resume (operator : bool) (exact index : nat)
    (s : maintenance_state) : maintenance_state :=
  match maintenance_hold s with
  | Some hold => if operator && (exact =? hold) then
                   Maintenance (maintenance_granted s) (maintenance_queued s) None index
                 else s
  | None => s
  end.

Definition maintenance_acquire (queued : bool) (s : maintenance_state) : maintenance_state :=
  match maintenance_hold s with
  | Some _ => s
  | None => Maintenance (maintenance_granted s || negb queued)
                        (maintenance_queued s || queued) None (maintenance_revision s)
  end.

Theorem maintenance_enter_never_removes_reservations operator expected index s :
  (maintenance_granted s = true \/ maintenance_queued s = true) ->
  maintenance_enter operator expected index s = s.
Proof.
  unfold maintenance_enter. destruct (operator && _), (maintenance_hold s); auto.
  intros E. apply orb_true_iff in E. now rewrite E.
Qed.

Theorem held_maintenance_blocks_both_acquisition_paths s hold queued :
  maintenance_hold s = Some hold -> maintenance_acquire queued s = s.
Proof. intros E. unfold maintenance_acquire. now rewrite E. Qed.

Theorem maintenance_wrong_resume_preserves_hold operator exact index s hold :
  maintenance_hold s = Some hold -> (operator = false \/ exact <> hold) ->
  maintenance_resume operator exact index s = s.
Proof.
  intros E [H|H]; unfold maintenance_resume; rewrite E.
  - now rewrite H.
  - apply Nat.eqb_neq in H. now rewrite H, andb_false_r.
Qed.

Theorem delayed_enter_cannot_reopen_after_resume s hold expected newindex :
  maintenance_hold s = Some hold -> expected <> newindex ->
  maintenance_enter true expected (S newindex) (maintenance_resume true hold newindex s) =
  maintenance_resume true hold newindex s.
Proof.
  intros E H. unfold maintenance_resume. rewrite E, Nat.eqb_refl. simpl.
  unfold maintenance_enter. simpl. apply Nat.eqb_neq in H. now rewrite H.
Qed.

(* Stdout reports an already-confirmed view or transition. If delivery
   fails, the response still names the confirmed hold and revision. *)
Definition maintenance_output (delivered : bool) (s : maintenance_state) :=
  (s, (if delivered then 0 else 1, maintenance_hold s, maintenance_revision s)).

Theorem failed_enter_output_reports_the_hold_and_keeps_acquisition_closed s index queued :
  maintenance_hold s = None -> maintenance_granted s = false -> maintenance_queued s = false ->
  let after := maintenance_enter true (maintenance_revision s) index s in
  let (state, response) := maintenance_output false after in
  response = (1, Some index, maintenance_revision s) /\
  maintenance_acquire queued state = state.
Proof.
  intros H G Q. unfold maintenance_enter, maintenance_output.
  rewrite Nat.eqb_refl. simpl. rewrite H, G, Q. now simpl.
Qed.

Theorem failed_resume_output_reports_the_new_revision_and_rejects_delayed_enter s hold index :
  maintenance_hold s = Some hold -> maintenance_revision s <> index ->
  let after := maintenance_resume true hold index s in
  let (state, response) := maintenance_output false after in
  response = (1, None, index) /\
  maintenance_enter true (maintenance_revision s) (S index) state = state.
Proof.
  intros H R. split.
  - unfold maintenance_resume. now rewrite H, Nat.eqb_refl.
  - now apply delayed_enter_cannot_reopen_after_resume.
Qed.

Print Assumptions failed_enter_output_reports_the_hold_and_keeps_acquisition_closed.
Print Assumptions failed_resume_output_reports_the_new_revision_and_rejects_delayed_enter.
