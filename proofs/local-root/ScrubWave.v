(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Section Wave.
  Context {Record Observation : Type}.
  Variable check : Record -> Observation.
  (* Workers produce indexed observations. Only the owner folds them into
     the report. Batching may not drop a position or reorder a finding. *)
  Theorem joined_wave_keeps_report_order a b :
    map check (a ++ b) = map check a ++ map check b.
  Proof. apply map_app. Qed.
  Theorem one_result_per_position wave : length (map check wave) = length wave.
  Proof. apply length_map. Qed.
End Wave.

Section DetachedReadOnlyWave.
  Context {View Record Observation : Type}.
  Variable view_eq : forall x y : View, {x = y} + {x <> y}.
  Variable check : View -> Record -> Observation.

  (* The carrier keeps its attachment alive. Dropping the owner is legal
     only with an exact member lease, in a normal read-only import. The
     pin bound counts one slot for scrub and one for foreground. *)
  Inductive State := Selected | Reading | Joined.
  Definition owner_held (state : State) : bool :=
    match state with Reading => false | _ => true end.
  Definition scrub_pins (state : State) : nat :=
    match state with Joined => 0 | _ => 1 end.
  Inductive step : State -> State -> Prop :=
  | release_owner_for_read : step Selected Reading
  | finish_and_join : step Reading Joined.

  Theorem unlocked_wave_keeps_one_pin state :
    owner_held state = false -> scrub_pins state = 1.
  Proof. destruct state; simpl; congruence. Qed.

  Theorem foreground_has_one_slot_while_scrub_reads :
    owner_held Reading = false /\ scrub_pins Reading + 1 <= 2.
  Proof. split; [reflexivity | apply le_n]. Qed.

  Theorem join_releases_the_pin_before_report state :
    step state Joined -> owner_held Joined = true /\ scrub_pins Joined = 0.
  Proof. intros _; split; reflexivity. Qed.

  (* None at a row means run its strict locked verification, not omit it.
     A changed view may not consume the joined result or report success. *)
  Definition finish selected now wave : option (list Observation) :=
    if view_eq selected now then Some (map (check selected) wave) else None.

  Theorem joined_view_reports_every_position selected wave :
    finish selected selected wave = Some (map (check selected) wave).
  Proof. unfold finish; destruct (view_eq selected selected); congruence. Qed.

  Theorem changed_view_refuses selected now wave :
    selected <> now -> finish selected now wave = None.
  Proof. intros H; unfold finish; destruct (view_eq selected now); congruence. Qed.
End DetachedReadOnlyWave.
