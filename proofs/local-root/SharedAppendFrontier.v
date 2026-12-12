(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

(* One raw member's append frontier. Tickets stand for exact identities;
   the runtime must bind the owner incarnation, member, range and births.
   The backend supplies original terminal evidence. Selector verification
   and the final seal are inputs from the existing canonical publisher. *)
Inductive purpose := Receipt | Canonical.
Inductive frontier := Idle | Reserved (ticket : nat) (p : purpose)
  | Writing (ticket : nat) (p : purpose) (live : bool)
  | Selecting (ticket : nat) | Fenced.
Inductive decision := Admit | Park (ticket : nat) | Reopen.
Inductive outcome := NoReply | ReceiptInstalled | CanonicalAcknowledged.

Definition admission f :=
  match f with
  | Idle => Admit
  | Reserved k _ | Writing k _ _ | Selecting k => Park k
  | Fenced => Reopen
  end.

Definition reserve f k p :=
  match admission f with
  | Admit => (Reserved k p, Admit)
  | wait => (f, wait)
  end.

(* The owner orders this transition before any potentially posted send.
   An untouched reservation can instead be withdrawn. *)
Definition issue f observed :=
  match f with
  | Reserved k p => if k =? observed then Writing k p true else f
  | _ => f
  end.

Definition withdraw f observed (proved_unsent : bool) :=
  match f with
  | Reserved k _ => if (k =? observed) && proved_unsent then Idle else f
  | _ => f
  end.

Definition abandon f :=
  match f with
  | Writing k p _ => Writing k p false
  | Selecting _ => Fenced
  | _ => f
  end.

Definition collect f observed terminal verified current : frontier * outcome :=
  match f with
  | Writing k p live =>
      if (k =? observed) && terminal then
        if live && verified && current then
          match p with
          | Receipt => (Idle, ReceiptInstalled)
          | Canonical => (Selecting k, NoReply)
          end
        else (Fenced, NoReply)
      else (f, NoReply)
  | _ => (f, NoReply)
  end.

Definition finish f observed verified_selection final_seal current : frontier * outcome :=
  match f with
  | Selecting k =>
      if k =? observed then
        if verified_selection && final_seal && current then (Idle, CanonicalAcknowledged)
        else (Fenced, NoReply)
      else (f, NoReply)
  | _ => (f, NoReply)
  end.

Theorem both_append_kinds_wait_on_the_existing_ticket k p live :
  admission (Writing k p live) = Park k /\ admission (Selecting k) = Park k.
Proof. now split. Qed.

Theorem a_second_reservation_cannot_replace_the_first k other p q :
  reserve (fst (reserve Idle k p)) other q = (Reserved k p, Park k).
Proof. reflexivity. Qed.

Theorem only_an_exact_proved_unsent_reservation_withdraws f seen unsent :
  f <> Idle -> withdraw f seen unsent = Idle ->
  exists p, f = Reserved seen p /\ unsent = true.
Proof.
  destruct f as [|k p|k p live|k|]; simpl; try congruence.
  destruct ((k =? seen) && unsent) eqn:E; [|discriminate].
  apply andb_true_iff in E as [Same Unsent].
  apply Nat.eqb_eq in Same. subst k. eauto.
Qed.

Theorem a_possibly_posted_ticket_cannot_withdraw k p unsent :
  withdraw (issue (Reserved k p) k) k unsent = Writing k p true.
Proof. simpl. now rewrite Nat.eqb_refl. Qed.

Theorem no_reservation_can_cross_a_pending_selection k other p :
  reserve (Selecting k) other p = (Selecting k, Park k).
Proof. reflexivity. Qed.

Theorem a_nonterminal_result_cannot_release_an_abandoned_write k p live seen verified current :
  collect (abandon (Writing k p live)) seen false verified current =
    (Writing k p false, NoReply).
Proof. simpl. now rewrite andb_false_r. Qed.

Theorem only_the_original_ticket_can_release_the_result k p live seen terminal verified current :
  seen <> k -> collect (Writing k p live) seen terminal verified current =
    (Writing k p live, NoReply).
Proof.
  intros Different. assert (NotSame : (k =? seen) = false).
  { apply Nat.eqb_neq. congruence. }
  now simpl; rewrite NotSame.
Qed.

Theorem draining_an_abandoned_write_fences_both_append_kinds k p live verified current :
  collect (abandon (Writing k p live)) k true verified current = (Fenced, NoReply) /\
  admission Fenced = Reopen.
Proof. simpl. rewrite Nat.eqb_refl. now split. Qed.

Theorem stable_receipt_and_canonical_have_distinct_outcomes k :
  collect (Writing k Receipt true) k true true true = (Idle, ReceiptInstalled) /\
  collect (Writing k Canonical true) k true true true = (Selecting k, NoReply).
Proof. simpl. rewrite Nat.eqb_refl. now split. Qed.

Theorem canonical_ack_requires_its_exact_selection_and_final_seal f seen selection seal current :
  finish f seen selection seal current = (Idle, CanonicalAcknowledged) ->
  f = Selecting seen /\ selection = true /\ seal = true /\ current = true.
Proof.
  destruct f as [|k p|k p live|k|]; simpl; try discriminate.
  destruct (k =? seen) eqn:Same; [|discriminate].
  apply Nat.eqb_eq in Same. subst k.
  destruct selection, seal, current; intuition discriminate.
Qed.

Print Assumptions both_append_kinds_wait_on_the_existing_ticket.
Print Assumptions a_second_reservation_cannot_replace_the_first.
Print Assumptions only_an_exact_proved_unsent_reservation_withdraws.
Print Assumptions a_possibly_posted_ticket_cannot_withdraw.
Print Assumptions no_reservation_can_cross_a_pending_selection.
Print Assumptions a_nonterminal_result_cannot_release_an_abandoned_write.
Print Assumptions only_the_original_ticket_can_release_the_result.
Print Assumptions draining_an_abandoned_write_fences_both_append_kinds.
Print Assumptions stable_receipt_and_canonical_have_distinct_outcomes.
Print Assumptions canonical_ack_requires_its_exact_selection_and_final_seal.

(* The adapter holds at most one waiting request. It has no member ticket
   until the running request has been collected and live identity rechecked. *)
Definition enqueue_successor (queued : option nat) (candidate : nat) :=
  match queued with None => Some candidate | Some _ => queued end.

Inductive successor_action := KeepWaiting | Discard | RecheckAndReserve.

Definition inspect_successor (f : frontier) (cancelled current : bool) :=
  if cancelled then Discard else
  match admission f with
  | Park _ => KeepWaiting
  | Reopen => Discard
  | Admit => if current then RecheckAndReserve else Discard
  end.

Lemma full_successor_slot_preserves_waiter prior later :
  enqueue_successor (Some prior) later = Some prior.
Proof. reflexivity. Qed.

Lemma successor_can_reserve_only_with_idle_frontier_and_live_request f c live :
  inspect_successor f c live = RecheckAndReserve -> f = Idle /\ c = false /\ live = true.
Proof. destruct c, f, live; simpl; intuition discriminate. Qed.

Lemma cancelled_successor_never_reserves f live :
  inspect_successor f true live = Discard.
Proof. reflexivity. Qed.

Lemma no_successor_after_failed_predecessor live :
  inspect_successor Fenced false live = Discard.
Proof. reflexivity. Qed.

Print Assumptions full_successor_slot_preserves_waiter.
Print Assumptions successor_can_reserve_only_with_idle_frontier_and_live_request.
Print Assumptions cancelled_successor_never_reserves.
Print Assumptions no_successor_after_failed_predecessor.

(* Body admission can leave an open ordinary Store transaction alone. The
   provider result only installs the immutable prefix; the dependencies of
   a later root selection are still certified by the owner. *)
Definition body_only_admit f prefix_safe :=
  match f with Idle => prefix_safe | _ => false end.

Definition certify_store (state : bool) (o : outcome) :=
  match o with CanonicalAcknowledged => true | _ => state end.

Lemma admitted_body_has_safe_idle_frontier f safe :
  body_only_admit f safe = true -> f = Idle /\ safe = true.
Proof. destruct f, safe; simpl; intuition discriminate. Qed.

Lemma stable_body_does_not_certify_an_open_store :
  certify_store false ReceiptInstalled = false.
Proof. reflexivity. Qed.

Print Assumptions admitted_body_has_safe_idle_frontier.
Print Assumptions stable_body_does_not_certify_an_open_store.

(* Waiting file operations keep ingress order. Taking a sync names the
   owner continuation, not a durability success. *)
Inductive waiting_file_op := WaitBody | WaitFileSync.

Definition next_file_op (f : frontier) (waiting : list waiting_file_op) :=
  match f, waiting with Idle, cons head _ => Some head | _, _ => None end.

Lemma later_body_cannot_overtake_file_sync tail :
  next_file_op Idle (cons WaitFileSync (cons WaitBody tail)) = Some WaitFileSync.
Proof. reflexivity. Qed.

Lemma held_or_fenced_frontier_cannot_resume_file_sync f waiting :
  next_file_op f waiting = Some WaitFileSync -> f = Idle.
Proof. destruct f, waiting; simpl; intuition discriminate. Qed.

Print Assumptions later_body_cannot_overtake_file_sync.
Print Assumptions held_or_fenced_frontier_cannot_resume_file_sync.

(* Existing handle registration needs live authority but owns no append.
   A truncating open is instead a mutation at the frontier. *)
Definition writable_open f (live truncates : bool) :=
  live && match f, truncates with Fenced, _ => false | Idle, _ => true
                               | _, true => false | _, false => true end.

Lemma writable_open_respects_permanent_fence live truncates :
  writable_open Fenced live truncates = false.
Proof. destruct live; reflexivity. Qed.

Lemma ready_writable_open_does_not_authorize_truncation k p :
  writable_open (Reserved k p) true false = true /\
  writable_open (Reserved k p) true true = false.
Proof. split; reflexivity. Qed.

Print Assumptions writable_open_respects_permanent_fence.
Print Assumptions ready_writable_open_does_not_authorize_truncation.

(* Each waiting body owns exactly one bounded chunk. Its inode is distinct
   from the active append and all other waiting bodies. *)
Definition body_slot_available (limit active inode : nat) (queued : list nat) :=
  (length queued <? limit) && negb ((active =? inode) || existsb (Nat.eqb inode) queued).

Lemma admitted_body_queue_stays_bounded limit active inode queued :
  body_slot_available limit active inode queued = true ->
  length (cons inode queued) <= limit.
Proof.
  unfold body_slot_available. intros H. apply andb_true_iff in H as [H _].
  apply Nat.ltb_lt in H. simpl. exact H.
Qed.

Lemma active_inode_cannot_wait_again limit inode queued :
  body_slot_available limit inode inode queued = false.
Proof. unfold body_slot_available. rewrite Nat.eqb_refl. apply andb_false_r. Qed.

Print Assumptions admitted_body_queue_stays_bounded.
Print Assumptions active_inode_cannot_wait_again.

(* Moving the existing coalesced transfer changes the performer, not the
   owner checks after it. A failed transfer cannot authorize a local retry. *)
Inductive batch_transfer := NotSent | Transferred | Ambiguous.
Definition may_retry_locally r :=
  match r with NotSent => true | _ => false end.
Definition batch_accepted r tail member_barrier readback :=
  match r with Transferred => tail && member_barrier && readback | _ => false end.

Theorem positioned_transfer_does_not_authorize_publication r tail barrier readback :
  batch_accepted r tail barrier readback = true ->
  r = Transferred /\ tail = true /\ barrier = true /\ readback = true.
Proof. destruct r, tail, barrier, readback; simpl; tauto || discriminate. Qed.

Theorem ambiguous_transfer_cannot_be_retried_locally : may_retry_locally Ambiguous = false.
Proof. reflexivity. Qed.

Print Assumptions positioned_transfer_does_not_authorize_publication.
Print Assumptions ambiguous_transfer_cannot_be_retried_locally.

Definition may_install_private_prefix f observed transfer tail barrier readback current :=
  match f with
  | Writing k Receipt true => (k =? observed) && current && batch_accepted transfer tail barrier readback
  | _ => false
  end.

Theorem uncollected_bytes_are_not_a_private_install k seen live tail barrier readback current :
  may_install_private_prefix (Writing k Receipt live) seen NotSent tail barrier readback current = false.
Proof. destruct live; simpl; now rewrite ?andb_false_r. Qed.

Theorem private_install_requires_current_ticket k seen live transfer tail barrier readback current :
  may_install_private_prefix (Writing k Receipt live) seen transfer tail barrier readback current = true ->
  k = seen /\ live = true /\ transfer = Transferred /\ tail = true /\ barrier = true /\ readback = true /\ current = true.
Proof.
  destruct live; simpl; [|discriminate].
  repeat rewrite andb_true_iff. intros [[Hk Hcurrent] Hbatch].
  apply Nat.eqb_eq in Hk.
  apply positioned_transfer_does_not_authorize_publication in Hbatch. tauto.
Qed.

Print Assumptions uncollected_bytes_are_not_a_private_install.
Print Assumptions private_install_requires_current_ticket.
