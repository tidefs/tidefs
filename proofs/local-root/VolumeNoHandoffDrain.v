(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* The caller holds the mounted owner throughout selection. The bounded
   candidate batch is the same one the drain would consume. Its protection
   set belongs to this Pool generation. The volume operation has independent
   publication and sync; this gate authorizes only the optional file drain. *)
Section VolumeTurn.
  Context {Entry Cursor : Type}.
  Variable is_protected : Entry -> bool.
  Variable next_cursor : list Entry -> Cursor.
  Inductive Trigger := BeforeVolumeWrite | OrdinaryDrain.
  Inductive Start := AdvanceOnly | CheckSelectedQueue.

  Definition unprotected batch := filter (fun e => negb (is_protected e)) batch.
  Definition start caller batch :=
    match caller, unprotected batch with
    | BeforeVolumeWrite, [] => AdvanceOnly
    | _, _ => CheckSelectedQueue
    end.

  Inductive Predecessor := FreshAndSynced | CleanRefusal | FailedCheckOrSync.
  Inductive Result := Advance (cursor : Cursor) | HandOff (batch : list Entry) | Keep | Fail.
  Definition turn caller batch predecessor :=
    match start caller batch, predecessor with
    | AdvanceOnly, _ => Advance (next_cursor batch)
    | CheckSelectedQueue, FreshAndSynced => HandOff batch
    | CheckSelectedQueue, CleanRefusal => Keep
    | CheckSelectedQueue, FailedCheckOrSync => Fail
    end.

  Definition selected_queue (live selected : list Entry) outcome :=
    match outcome with HandOff _ => live | _ => selected end.

  Theorem advance_leaves_selected_queue_and_all_obligations live selected caller batch predecessor cursor :
    turn caller batch predecessor = Advance cursor ->
    caller = BeforeVolumeWrite /\ unprotected batch = [] /\
    cursor = next_cursor batch /\ selected_queue live selected (Advance cursor) = selected.
  Proof.
    unfold turn, start. destruct caller, (unprotected batch), predecessor; cbn;
      try discriminate; intros E; inversion E; auto.
  Qed.

  Theorem advancing_never_bypasses_an_unprotected_item caller batch predecessor cursor e :
    turn caller batch predecessor = Advance cursor -> In e batch -> is_protected e = true.
  Proof.
    intros H Hin. destruct (advance_leaves_selected_queue_and_all_obligations [] [] _ _ _ _ H)
      as [_ [empty _]]. destruct (is_protected e) eqn:E; auto.
    assert (In e (unprotected batch)) as impossible.
    { unfold unprotected; apply filter_In; now rewrite E. }
    now rewrite empty in impossible.
  Qed.

  Theorem real_handoff_needs_fresh_selection_and_barrier caller batch predecessor items :
    turn caller batch predecessor = HandOff items ->
    predecessor = FreshAndSynced /\ batch = items.
  Proof.
    unfold turn; destruct (start caller batch), predecessor; try discriminate.
    intros E. now inversion E.
  Qed.

  Theorem candidate_with_work_preserves_refusal_and_failure caller batch :
    unprotected batch <> [] ->
    turn caller batch CleanRefusal = Keep /\ turn caller batch FailedCheckOrSync = Fail.
  Proof. unfold turn, start. destruct caller, (unprotected batch); intuition discriminate. Qed.

  Theorem ordinary_turn_still_checks_even_without_candidates batch predecessor :
    turn OrdinaryDrain batch predecessor =
    match predecessor with FreshAndSynced => HandOff batch | CleanRefusal => Keep | FailedCheckOrSync => Fail end.
  Proof. destruct predecessor; reflexivity. Qed.
End VolumeTurn.

Print Assumptions advance_leaves_selected_queue_and_all_obligations.
Print Assumptions advancing_never_bypasses_an_unprotected_item.
Print Assumptions real_handoff_needs_fresh_selection_and_barrier.
Print Assumptions candidate_with_work_preserves_refusal_and_failure.
Print Assumptions ordinary_turn_still_checks_even_without_candidates.
