(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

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
