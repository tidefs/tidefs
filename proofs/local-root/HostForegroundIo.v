(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Each lane holds at most one job per worker. The importer may take the
   writer fence only when the owner and every delegated writer drop theirs. *)
Inductive lane := ReadLane | WriteLane.
Record host_state := HostState { read_busy : nat; write_busy : nat }.
Definition active lane_id state :=
  match lane_id with ReadLane => read_busy state | WriteLane => write_busy state end.
Definition admit lane_id cap state :=
  if active lane_id state <? cap then
    match lane_id with
    | ReadLane => HostState (S (read_busy state)) (write_busy state)
    | WriteLane => HostState (read_busy state) (S (write_busy state))
    end else state.

Theorem lane_admission_preserves_independent_bounds r w state lane_id :
  read_busy state <= r -> write_busy state <= w ->
  let after := admit lane_id (match lane_id with ReadLane => r | WriteLane => w end) state in
  read_busy after <= r /\ write_busy after <= w.
Proof.
  destruct lane_id; intros R W; unfold admit; simpl.
  - destruct (read_busy state <? r) eqn:E; simpl;
      try apply Nat.ltb_lt in E; lia.
  - destruct (write_busy state <? w) eqn:E; simpl;
      try apply Nat.ltb_lt in E; lia.
Qed.

Definition may_import (owner_holds_fence : bool) (delegated_writes : nat) :=
  owner_holds_fence = false /\ delegated_writes = 0.

Theorem delegated_write_excludes_reimport owner n :
  ~ may_import owner (S n).
Proof. unfold may_import. lia. Qed.

From Stdlib Require Import List.
Import ListNotations.

(* The one batched completion is not visible until every range has either
   returned exact bytes or the entire request has failed. The mount splits
   the successful result in request order, using the original geometry. *)
Definition pack (ranges : list (list nat)) := concat ranges.

Theorem completion_preserves_first_range row rows :
  firstn (length row) (pack (row :: rows)) = row /\
  skipn (length row) (pack (row :: rows)) = pack rows.
Proof.
  change (firstn (length row) (row ++ pack rows) = row /\
          skipn (length row) (row ++ pack rows) = pack rows).
  induction row as [|x row [Take Drop]].
  - simpl. auto.
  - simpl. rewrite Take, Drop. auto.
Qed.

(* The owner joins in roster order. An unsuccessful, missing, or uncertain
   completion is not an approval to run the publication barrier. *)
Definition all_completed (statuses : list bool) := forallb (fun done => done) statuses.

Theorem publication_requires_every_member statuses :
  all_completed statuses = true -> ~ In false statuses.
Proof.
  unfold all_completed. rewrite forallb_forall. intros Joined Failed.
  specialize (Joined false Failed). discriminate.
Qed.

(* Selection captures both physical locations under one owner admission.
   Each location remains pinned until verification; the copied receipt is
   evidence only for the manifest generation and target selected at admission. *)
Definition accepts_chunk expected_generation expected_target wire_generation wire_target
    (valid_receipt valid_payload : bool) :=
  (expected_generation =? wire_generation) && (expected_target =? wire_target)
  && valid_receipt && valid_payload.

Theorem completed_chunk_matches_admission generation target actual_generation actual_target receipt payload :
  accepts_chunk generation target actual_generation actual_target receipt payload = true ->
  generation = actual_generation /\ target = actual_target /\ receipt = true /\ payload = true.
Proof.
  unfold accepts_chunk. repeat rewrite Bool.andb_true_iff.
  repeat rewrite Nat.eqb_eq. tauto.
Qed.

(* A later owner admission can only use a deferred manifest when both
   the live file version and its exact receipted slot still match. *)
Definition manifest_is_current file_version selected_version live_slot selected_slot :=
  (file_version =? selected_version) && (live_slot =? selected_slot).

Theorem no_chunk_selection_from_superseded_manifest v w a b :
  v <> w \/ a <> b -> manifest_is_current v w a b = false.
Proof.
  intros H. destruct (manifest_is_current v w a b) eqn:E; [|reflexivity].
  unfold manifest_is_current in E. apply andb_true_iff in E as [V S].
  apply Nat.eqb_eq in V, S. tauto.
Qed.

(* Loss of successful completion is sticky within one import. A later
   completion cannot authorize another write under that same custody. *)
Definition write_fence uncertain completed := uncertain || negb completed.

Theorem no_further_delegation_after_uncertain_write later :
  write_fence (write_fence false false) later = true.
Proof. reflexivity. Qed.

(* The adapter compares the accepted range generation at reply time,
   serialized with updates to the same invalidation state. *)
Definition reply_uses_old_bytes captured current := current <=? captured.

Theorem overlapping_invalidation_rejects_delayed_reply captured current :
  captured < current -> reply_uses_old_bytes captured current = false.
Proof. unfold reply_uses_old_bytes. now apply Nat.leb_gt. Qed.
