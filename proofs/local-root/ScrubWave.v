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
