(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* One key's projection of the validated raw replay prefix. The Pool uses
   distinct keys, globally orders the phase barriers, and keeps exclusive
   write authority. Record decoding, root coverage, and actual durability
   of the member barriers are outside this model. *)
Inductive event := Prepare | Commit | RetirePayload | RetireReceipt | Clear.
Definition protocol := [Prepare; Commit; RetirePayload; RetireReceipt; Clear].
Definition prefix (events : list event) := exists suffix, protocol = events ++ suffix.

Definition committed (events : list event) := 2 <= length events.
Definition payload_present (events : list event) := length events < 3.
Definition receipt_present (events : list event) := length events < 4.
Definition handoff_present (events : list event) := 0 < length events < 5.
Definition logically_present (events : list event) :=
  payload_present events /\ receipt_present events /\ ~ (committed events /\ handoff_present events).

Lemma replayable_prefix_bound events : prefix events -> length events <= 5.
Proof.
  intros [suffix H]. apply (f_equal (@length event)) in H.
  rewrite length_app in H. cbn in H. lia.
Qed.

Theorem prepare_does_not_hide_object events :
  prefix events -> ~ committed events -> logically_present events.
Proof. unfold logically_present, payload_present, receipt_present, committed; lia. Qed.

Theorem committed_never_resurrects events :
  prefix events -> committed events -> ~ logically_present events.
Proof.
  unfold logically_present, payload_present, receipt_present, handoff_present, committed.
  lia.
Qed.

Theorem unfinished_cleanup_keeps_handoff events :
  prefix events -> committed events ->
  (payload_present events \/ receipt_present events) -> handoff_present events.
Proof. unfold handoff_present, committed, payload_present, receipt_present; lia. Qed.

Theorem acknowledged_cleanup_removes_exact_pair events :
  prefix events -> length events = length protocol ->
  ~ payload_present events /\ ~ receipt_present events /\ ~ handoff_present events.
Proof. unfold protocol, payload_present, receipt_present, handoff_present; cbn; lia. Qed.

(* A live Pool observation classifies the exact payload and receipt under
   the same mutable owner that stages the handoff. Unknown, rejected, and
   absent rows receive no deletion authority here. This model does not
   verify Rust decoding or the carrier's persisted barriers. *)
Section SelectedRows.
  Context {K B : Type}.
  Variable exact_current : K -> option B.
  Variable permits : B -> bool.
  Definition admitted (key : K) : bool :=
    match exact_current key with
    | Some birth => permits birth
    | None => false
    end.

  Theorem handoff_requires_exact_admitted_birth keys key :
    In key (filter admitted keys) ->
    exists birth, exact_current key = Some birth /\ permits birth = true.
  Proof.
    rewrite filter_In. intros [_ H]. unfold admitted in H.
    destruct (exact_current key) as [birth|]; [now exists birth | discriminate].
  Qed.
End SelectedRows.

(* A persisted queue may lag the strictly sealed handoff. Completing the
   exact row needs no second pool-wide barrier: a queue that has already
   forgotten the row can only follow the complete, durable raw prefix. *)
Definition queue_still_owns (events : list event) (queued : bool) :=
  queued = true \/ (prefix events /\ length events = length protocol).

Theorem unqueued_raw_row_has_no_remaining_effects events :
  queue_still_owns events false ->
  ~ payload_present events /\ ~ receipt_present events /\ ~ handoff_present events.
Proof.
  intros [H|[H done]]; [discriminate |].
  now apply acknowledged_cleanup_removes_exact_pair.
Qed.

(* An uncertain replay consumes the open attempt, even if a subsequent
   cold import can verify that the batch actually reached the member. *)
Inductive replay_result := Verified | Deferred | Uncertain.
Definition may_finish_open replay :=
  match replay with Verified | Deferred => true | Uncertain => false end.

Definition may_upgrade_labels replay needs_upgrade :=
  if may_finish_open replay then needs_upgrade else false.

Theorem uncertain_replay_stops_open needs_upgrade :
  may_finish_open Uncertain = false /\
  may_upgrade_labels Uncertain needs_upgrade = false.
Proof. split; reflexivity. Qed.

Print Assumptions uncertain_replay_stops_open.
