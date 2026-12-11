(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One explicitly admitted ticket. The owner gives each admission a fresh
   serial and changes the incarnation on reopen. A ticket in Ready has not
   authorized staging yet. Observations of a selected root are read-only. *)
Record ticket := { mount : nat; serial : nat }.
Definition matches a b := (mount a =? mount b) && (serial a =? serial b).

Inductive phase := Ready | Staging | Selected | Sealed | Installed | Fenced.
Definition submit slot presented p :=
  match p with Ready => if matches slot presented then Staging else Ready | _ => p end.

Definition install p (valid : bool) :=
  match p with Sealed => if valid then Installed else Fenced | _ => p end.

Definition seal p (durable : bool) :=
  match p with Selected => if durable then Sealed else Fenced | _ => p end.

Definition acknowledges p := match p with Installed => true | _ => false end.
Definition serves p := match p with Selected | Sealed | Fenced => false | _ => true end.

Theorem foreign_mount_cannot_start slot presented :
  mount slot <> mount presented -> submit slot presented Ready = Ready.
Proof.
  intro H. simpl. unfold matches. apply Nat.eqb_neq in H. now rewrite H.
Qed.

Theorem expired_ticket_cannot_start slot presented :
  serial slot <> serial presented -> submit slot presented Ready = Ready.
Proof.
  intro H. simpl. unfold matches. apply Nat.eqb_neq in H. now rewrite H, andb_false_r.
Qed.

Theorem submit_consumes_ticket slot presented p :
  submit slot presented (submit slot presented p) = submit slot presented p.
Proof.
  destruct p; try reflexivity. unfold submit.
  destruct (matches slot presented); reflexivity.
Qed.

Theorem sealed_before_install_is_not_an_acknowledgment :
  acknowledges Selected = false /\ serves Selected = false /\
  acknowledges (seal Selected true) = false /\ serves (seal Selected true) = false.
Proof. now repeat split. Qed.

Theorem install_failure_fences_without_acknowledgment :
  install Sealed false = Fenced /\
  acknowledges (install Sealed false) = false /\ serves (install Sealed false) = false.
Proof. now repeat split. Qed.

Theorem new_acknowledgment_requires_seal_and_install durable valid :
  acknowledges (install (seal Selected durable) valid) = true -> durable = true /\ valid = true.
Proof. destruct durable, valid; simpl; intuition discriminate. Qed.

(* Distinct results, not phases or live acknowledgments. The caller must
   supply exact authenticated root references and distinct old/new identities. *)
Inductive cold_observation := PredecessorSelected | SuccessorSelected | Unknown.
Definition observe_cold before after selected :=
  if selected =? before then PredecessorSelected
  else if selected =? after then SuccessorSelected else Unknown.

Theorem selected_successor_after_install_failure before after :
  after <> before ->
  observe_cold before after after = SuccessorSelected /\
  acknowledges (install Sealed false) = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold observe_cold. now rewrite H, Nat.eqb_refl. Qed.

Theorem displaced_selection_is_unknown before after selected :
  selected <> before -> selected <> after -> observe_cold before after selected = Unknown.
Proof. intros Hold Hnew. apply Nat.eqb_neq in Hold, Hnew. unfold observe_cold. now rewrite Hold, Hnew. Qed.

Print Assumptions foreign_mount_cannot_start.
Print Assumptions expired_ticket_cannot_start.
Print Assumptions submit_consumes_ticket.
Print Assumptions sealed_before_install_is_not_an_acknowledgment.
Print Assumptions install_failure_fences_without_acknowledgment.
Print Assumptions new_acknowledgment_requires_seal_and_install.
Print Assumptions selected_successor_after_install_failure.
Print Assumptions displaced_selection_is_unknown.

(* Fencing admission does not revoke a page already accessible to a client.
   A supervisor stop is a distinct event, as is resolution of member I/O. *)
Definition cached_read_available (_ : phase) (page_accessible : bool) := page_accessible.

Theorem fenced_owner_does_not_imply_cached_read_revocation :
  serves Fenced = false /\ cached_read_available Fenced true = true.
Proof. now split. Qed.

Definition may_serve_reopened (carrier_stopped io_resolved signed_root_verified : bool) :=
  carrier_stopped && io_resolved && signed_root_verified.

Theorem reopen_requires_carrier_stop_io_resolution_and_verified_root stopped io verified :
  may_serve_reopened stopped io verified = true -> stopped = true /\ io = true /\ verified = true.
Proof. unfold may_serve_reopened. now rewrite !andb_true_iff; intuition. Qed.

Print Assumptions fenced_owner_does_not_imply_cached_read_revocation.
Print Assumptions reopen_requires_carrier_stop_io_resolution_and_verified_root.

(* The failure path uses a retained handle. Neither the currently visible
   mount nor the result of the abort establishes member completion. *)
Definition abort_target (bound : option nat) (_visible : nat) := bound.

Theorem covered_mount_does_not_redirect_abort original replacement :
  original <> replacement -> abort_target (Some original) replacement <> Some replacement.
Proof. unfold abort_target. congruence. Qed.

Theorem abort_with_unresolved_io_cannot_open_service verified :
  may_serve_reopened true false verified = false.
Proof. reflexivity. Qed.

Print Assumptions covered_mount_does_not_redirect_abort.
Print Assumptions abort_with_unresolved_io_cannot_open_service.

(* Collect a finished original session without dispatching pathname unmount
   or the ordinary commit and export actions. This says nothing about
   independent provider custody, which still gates reopen separately. *)
Definition collect_failed_session (session : nat) (finished : bool) :=
  if finished then Some (session, false, false) else None.

Theorem live_session_stays_in_custody session :
  collect_failed_session session false = None.
Proof. reflexivity. Qed.

Theorem collection_keeps_identity_and_skips_clean_close session target unmount clean_close :
  collect_failed_session session true = Some (target, unmount, clean_close) ->
  target = session /\ unmount = false /\ clean_close = false.
Proof. simpl. intros [= <- <- <-]. now repeat split. Qed.

Print Assumptions live_session_stays_in_custody.
Print Assumptions collection_keeps_identity_and_skips_clean_close.

(* The small live update is admitted under the same owner borrow that
   selects and seals. Failure to acquire existing slots is pre-selection. *)
Definition prepared_install (slots_ready selected sealed : bool) :=
  if slots_ready then install (seal (if selected then Selected else Staging) sealed) true
  else Ready.

Theorem unprepared_slots_refuse_before_selection selected sealed :
  prepared_install false selected sealed = Ready.
Proof. reflexivity. Qed.

Theorem prepared_ack_requires_slots_selection_and_seal ready selected sealed :
  acknowledges (prepared_install ready selected sealed) = true ->
  ready = true /\ selected = true /\ sealed = true.
Proof. destruct ready, selected, sealed; simpl; intuition discriminate. Qed.

Print Assumptions unprepared_slots_refuse_before_selection.
Print Assumptions prepared_ack_requires_slots_selection_and_seal.
