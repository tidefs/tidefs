(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* The Pool reader distinguishes an absent selection from read failure.
   An authenticated filesystem root is identified by its exact generation
   here; the runtime additionally verifies the selected bytes and graph.
   Raw slot observations are diagnostic only. *)
Inductive selection := Absent | Selected (generation : nat) | Failed.
Inductive report := Empty | Committed (generation : nat) | Refused.

Definition probe (selected : selection) (raw_slots : list nat) : report :=
  match selected, raw_slots with
  | Selected generation, _ => Committed generation
  | Failed, _ => Refused
  | Absent, nil => Empty
  | Absent, _ => Refused
  end.

Theorem reports_only_verified_selection selected raw_slots generation :
  probe selected raw_slots = Committed generation <-> selected = Selected generation.
Proof. destruct selected, raw_slots; simpl; split; congruence. Qed.

Theorem does_not_fall_back_after_selected_failure raw_slots :
  probe Failed raw_slots = Refused.
Proof. now destruct raw_slots. Qed.

(* Writable bootstrap is permitted only for an absent selection without
   raw slot evidence. The read-only mount preflight reports the same decision
   before the caller can activate the member. *)
Definition may_initialize (selected : selection) (raw_slots : list nat) : bool :=
  match probe selected raw_slots with
  | Empty => true
  | _ => false
  end.

Theorem initializes_only_without_selection_or_raw_evidence selected raw_slots :
  may_initialize selected raw_slots = true <->
  selected = Absent /\ raw_slots = nil.
Proof. destruct selected, raw_slots; simpl; split; intuition discriminate. Qed.

(* A retired format marker is refusal evidence, not a root candidate.
   Check it only when assessing bootstrap, never when opening a verified
   canonical selection. The Pool supplies the raw evidence observations. *)
Definition may_bootstrap selected raw_slots (retired_marker : bool) :=
  if retired_marker then false else may_initialize selected raw_slots.

Theorem bootstrap_requires_no_retired_or_slot_evidence selected raw_slots retired_marker :
  may_bootstrap selected raw_slots retired_marker = true <->
  selected = Absent /\ raw_slots = nil /\ retired_marker = false.
Proof.
  destruct retired_marker; simpl; [split; intuition discriminate |].
  rewrite initializes_only_without_selection_or_raw_evidence. intuition.
Qed.

Print Assumptions reports_only_verified_selection.
Print Assumptions does_not_fall_back_after_selected_failure.
Print Assumptions initializes_only_without_selection_or_raw_evidence.
Print Assumptions bootstrap_requires_no_retired_or_slot_evidence.
