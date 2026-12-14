(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool.
Require Import Holder CachePublish.
Require QueueRecall.
(* Local map and cache are distinct. A selector designates an ordinal, not a
   self-authorizing digest. Context fields stand for injectively bound identities
   after TLS peer authentication; cryptographic implementation is not modeled. *)
Record demand_context := Demand { pair_id:nat; ord:nat; frame_id:nat }.
Definition select_frame h g root view (local_map:nat->option nat) (cached:nat->bool)
 (limit local_pair requested:nat) (c:demand_context) :=
 match local_map requested with None=>None | Some f=>
 if (requested <? limit) && (pair_id c =? local_pair) && (ord c =? requested) &&
    (frame_id c =? f) && cached f && publishable h g root view then Some f else None end.
Theorem demand_exact h g root view m cached limit p n c f :
 select_frame h g root view m cached limit p n c=Some f <->
 m n=Some f /\ n<limit /\ pair_id c=p /\ ord c=n /\ frame_id c=f /\
 cached f=true /\ publishable h g root view=true.
Proof. unfold select_frame. destruct (m n) as [v|]; [|intuition congruence].
 destruct (_ && _) eqn:E.
 - repeat rewrite andb_true_iff in E. rewrite Nat.ltb_lt,!Nat.eqb_eq in E.
   split; [intros [= <-];tauto|intros [[= <-] _];reflexivity].
 - split; [discriminate|]. intros [[= <-] [L [P [O [F [C G]]]]]].
   apply Nat.ltb_lt in L. rewrite P,O,F,!Nat.eqb_refl,C,G,L in E. discriminate. Qed.
Theorem recalled_demand_refused h closed g root view es m cache limit p n c : g<=closed ->
 select_frame (run es (recall h closed)) g root view m cache limit p n c=None.
Proof. intros L. unfold select_frame. destruct (m n); auto.
 now rewrite (recalled_fill_cannot_publish h closed g root view es L),andb_false_r. Qed.

(* The cold loader may claim success without installing a payload. Selection
   reads the actual cache after that call. READY is independently validated;
   submission under the holder lock observes the grant again. No provider
   operation has happened for NotSubmitted. An attempted post with an unknown
   result must retain its pin, as in StageDrain's Quarantined phase. *)
Inductive submission := NotSubmitted | InFlight (frame:nat) | Uncertain (frame:nat).
Definition submit_selected h g root view (ready accepted:bool) (chosen:option nat) :=
 match chosen with None=>NotSubmitted | Some f=>
 if ready && publishable h g root view then
   if accepted then InFlight f else Uncertain f else NotSubmitted end.
Theorem empty_load_cannot_post at_encode at_post g root view m actual limit p n ctx ready accepted f :
 m n=Some f -> actual f=false ->
 submit_selected at_post g root view ready accepted
   (select_frame at_encode g root view m actual limit p n ctx)=NotSubmitted.
Proof. intros M C. unfold select_frame. rewrite M,C,andb_false_r. reflexivity. Qed.
Theorem recall_between_load_and_submit h closed g root view es chosen ready accepted : g<=closed ->
 submit_selected (run es (recall h closed)) g root view ready accepted chosen=NotSubmitted.
Proof. intros L. unfold submit_selected. destruct chosen; auto.
 now rewrite (recalled_fill_cannot_publish h closed g root view es L),andb_false_r. Qed.
Theorem uncertain_is_an_attempt h g root view ready selected f :
 submit_selected h g root view ready false selected=Uncertain f <->
 selected=Some f /\ ready=true /\ publishable h g root view=true.
Proof. unfold submit_selected. destruct selected as [x|]; [|intuition congruence].
 destruct (ready && publishable h g root view) eqn:E.
 - apply andb_true_iff in E. split; [intros [= ->];tauto|intros [[= ->] _];reflexivity].
 - split; [discriminate|]. intros [_ [R P]]. rewrite R,P in E. discriminate. Qed.

(* Waiting for a read-only poll is scheduling, not admission. A demand
   still needs an independently checked pair and the original send gate. *)
Definition admit_source_demand (stopped recalled fresh_pair : bool) :=
  negb stopped && negb recalled && fresh_pair.

Theorem demand_ingress_requires_current_pair stopped recalled :
  admit_source_demand stopped recalled false = false.
Proof. unfold admit_source_demand. now rewrite andb_false_r. Qed.

Inductive ingress_lookup := CheckedPair | CheckedAbsent | UnconfirmedLookup.
Inductive ingress_step := AcceptTLS | ReportCheckedAbsent | ReportUnconfirmed.
Definition source_ingress (lookup : ingress_lookup) : ingress_step :=
  match lookup with
  | CheckedPair => AcceptTLS
  | CheckedAbsent => ReportCheckedAbsent
  | UnconfirmedLookup => ReportUnconfirmed
  end.

Theorem only_checked_pair_can_enter_tls lookup :
  source_ingress lookup = AcceptTLS <-> lookup = CheckedPair.
Proof. destruct lookup; simpl; intuition discriminate. Qed.

Theorem failed_lookup_is_not_checked_absence :
  source_ingress UnconfirmedLookup <> source_ingress CheckedAbsent.
Proof. discriminate. Qed.

Theorem ready_recall_excludes_new_demand stopped fresh_pair :
  admit_source_demand stopped true fresh_pair = false.
Proof. now destruct stopped, fresh_pair. Qed.

Theorem demand_with_pending_poll_needs_same_send_gate h closed g root view es chosen ready accepted :
  g <= closed ->
  submit_selected (run es (recall h closed)) g root view ready accepted chosen = NotSubmitted.
Proof. apply recall_between_load_and_submit. Qed.

(* A diagnostic attempt is not an authority step. A full destination
   returns OutputError and cannot alter the next checked transition. *)
Definition after_source_message (checked : bool) (output : QueueRecall.progress_result) :=
  match output with QueueRecall.Printed | QueueRecall.OutputError => checked end.

Theorem full_source_pipe_preserves_checked_steps staged recovered granted stopped recalled pair drained returned :
  let output := QueueRecall.pipe_progress staged false in
  output = QueueRecall.OutputError /\
  after_source_message (recovered && granted) output = (recovered && granted) /\
  after_source_message (admit_source_demand stopped recalled pair) output =
    admit_source_demand stopped recalled pair /\
  after_source_message (drained && returned) output = (drained && returned).
Proof. destruct staged; repeat split; reflexivity. Qed.

(* Refusing attachment before a device exists still requires the residency
   pin to complete and the checkpoint and exact return to be confirmed. *)
Definition reader_refusal_clears_grant pin_completed checkpoint returned output :=
  after_source_message (pin_completed && checkpoint && returned) output.

Theorem full_reader_pipe_preserves_exact_unused_return staged pin_completed checkpoint returned :
  reader_refusal_clears_grant pin_completed checkpoint returned (QueueRecall.pipe_progress staged false) =
  (pin_completed && checkpoint && returned).
Proof. now destruct staged. Qed.

(* A refused writer may return only if the adapter proves allocation was
   not attempted and released the unused queue. A full pipe proves neither. *)
Definition writer_refusal_clears_grant allocation_attempted unused_queue checkpoint returned output :=
  after_source_message (negb allocation_attempted && unused_queue && checkpoint && returned) output.

Theorem full_writer_pipe_preserves_exact_unused_return staged attempted unused checkpoint returned :
  writer_refusal_clears_grant attempted unused checkpoint returned (QueueRecall.pipe_progress staged false) =
  (negb attempted && unused && checkpoint && returned).
Proof. now destruct staged. Qed.

Print Assumptions full_writer_pipe_preserves_exact_unused_return.
Print Assumptions full_reader_pipe_preserves_exact_unused_return.
Print Assumptions full_source_pipe_preserves_checked_steps.
Print Assumptions demand_ingress_requires_current_pair.
Print Assumptions only_checked_pair_can_enter_tls.
Print Assumptions failed_lookup_is_not_checked_absence.
Print Assumptions ready_recall_excludes_new_demand.
Print Assumptions demand_with_pending_poll_needs_same_send_gate.
