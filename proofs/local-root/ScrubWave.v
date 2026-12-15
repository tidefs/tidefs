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

From Stdlib Require Import Arith Bool Lia.

(* The owner still joins this bounded wave. Only its scrub pin changes;
   a foreground read takes one shared slot and reuse needs zero pins. *)
Definition scrub_shared (read_only qualified pressure : bool) :=
  read_only || (qualified && negb pressure).

Definition occupied_scrub_slots (shared : bool) := if shared then 1 else 2.
Definition another_reader slots := (slots + 1 <=? 2).
Definition may_reuse slots := Nat.eqb slots 0.

Theorem writable_sharing_requires_qualified_no_pressure qualified pressure :
  scrub_shared false qualified pressure = true -> qualified = true /\ pressure = false.
Proof. destruct qualified, pressure; simpl; intros H; try discriminate; auto. Qed.

Theorem shared_scrub_leaves_one_reader_slot :
  another_reader (occupied_scrub_slots true) = true /\
  another_reader (occupied_scrub_slots true + 1) = false.
Proof. split; reflexivity. Qed.

Theorem scrub_pin_still_refuses_reuse shared :
  may_reuse (occupied_scrub_slots shared) = false.
Proof. destruct shared; reflexivity. Qed.

Print Assumptions writable_sharing_requires_qualified_no_pressure.
Print Assumptions shared_scrub_leaves_one_reader_slot.
Print Assumptions scrub_pin_still_refuses_reuse.
