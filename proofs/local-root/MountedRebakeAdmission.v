(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One optional lane. Cancel requests discard; only collection after
   completion returns the lane. This models neither provider completion
   nor freshness of any FUSE queue sample. *)
Inductive slot := Empty | Running | Discarding | Prepared | Closing | Closed.
Definition offer s demand owner_ready budget_ready :=
  match s with
  | Empty => if negb demand && owner_ready && budget_ready then Running else Empty
  | _ => s
  end.
Definition cancel s :=
  match s with Running => Discarding | Prepared => Empty | _ => s end.
Definition collect s (terminal : bool) :=
  if terminal then match s with
    | Running => Prepared | Discarding => Empty | Closing => Closed | _ => s
  end else s.
(* A terminal report does not transfer custody while the owner is busy.
   Once the owner is available, a demand sample discards the report. *)
Definition collect_with_owner s (terminal owner_ready demand : bool) :=
  if owner_ready then collect (if demand then cancel s else s) terminal else s.

Theorem busy_owner_retains_terminal_slot demand budget :
  offer (collect_with_owner Running true false demand) demand true budget = Running.
Proof. reflexivity. Qed.

Theorem demand_discards_terminal_report :
  collect_with_owner Running true true true = Empty.
Proof. reflexivity. Qed.

Theorem collect_quiet_terminal_report :
  collect_with_owner Running true true false = Prepared.
Proof. reflexivity. Qed.

Definition shutdown s :=
  match s with Running | Discarding | Closing => Closing | _ => Closed end.
Definition can_select s demand quiescent exact :=
  match s with Prepared => negb demand && quiescent && exact | _ => false end.

Theorem no_second_offer_before_cancelled_work_is_collected demand ready budget :
  offer (collect (cancel Running) false) demand ready budget = Discarding /\
  collect (cancel Running) true = Empty.
Proof. now split. Qed.

Theorem shutdown_keeps_issued_custody_and_closes_after_collection demand ready budget :
  offer (collect (shutdown Running) false) demand ready budget = Closing /\
  collect (shutdown Running) true = Closed.
Proof. now split. Qed.

Theorem closed_slot_cannot_reopen_on_an_offer demand ready budget :
  offer Closed demand ready budget = Closed.
Proof. reflexivity. Qed.

Theorem terminal_result_needs_fresh_admission_before_selection s demand quiet exact :
  can_select s demand quiet exact = true ->
  s = Prepared /\ demand = false /\ quiet = true /\ exact = true.
Proof. destruct s, demand, quiet, exact; simpl; intuition discriminate. Qed.

(* Signed bytes do not convey mutation authority. The owner checks the
   originating capture and both sets of births before staging. *)
Definition can_stage_signed s capture source_births staged_births :=
  match s with
  | Prepared => capture && source_births && staged_births
  | _ => false
  end.

Theorem signed_stage_needs_current_births s capture source_births staged_births :
  can_stage_signed s capture source_births staged_births = true ->
  s = Prepared /\ capture = true /\ source_births = true /\ staged_births = true.
Proof. destruct s, capture, source_births, staged_births; simpl; intuition discriminate. Qed.

(* The displaced resident has one charge. A successful install hands
   it back with the retired entry; a refusal leaves the cache unchanged. *)
Definition install_cache (selected : bool) resident : nat * nat :=
  if selected then (0, resident) else (resident, 0).

Theorem install_cache_keeps_exact_charge selected resident :
  let '(live, displaced) := install_cache selected resident in
  live + displaced = resident.
Proof. destruct selected; simpl; auto using Nat.add_0_r. Qed.

Theorem refusal_keeps_resident_charge resident :
  install_cache false resident = (resident, 0).
Proof. reflexivity. Qed.

(* Atomic admission is assumed. The finite limit includes one slot that
   optional work cannot occupy; foreground is allowed to be using it. *)
Definition optional_fits cap optional foreground :=
  (S optional <? cap) && (S optional + foreground <=? cap).

Theorem optional_admission_keeps_headroom_and_respects_total_cap cap opt fg :
  optional_fits cap opt fg = true ->
  S opt < cap /\ S opt + fg <= cap.
Proof. unfold optional_fits. rewrite andb_true_iff, Nat.ltb_lt, Nat.leb_le. tauto. Qed.

Theorem a_single_slot_is_never_optional opt fg : optional_fits 1 opt fg = false.
Proof. destruct opt; reflexivity. Qed.

Print Assumptions no_second_offer_before_cancelled_work_is_collected.
Print Assumptions shutdown_keeps_issued_custody_and_closes_after_collection.
Print Assumptions closed_slot_cannot_reopen_on_an_offer.
Print Assumptions terminal_result_needs_fresh_admission_before_selection.
Print Assumptions optional_admission_keeps_headroom_and_respects_total_cap.
Print Assumptions a_single_slot_is_never_optional.

Print Assumptions busy_owner_retains_terminal_slot.
Print Assumptions demand_discards_terminal_report.
Print Assumptions collect_quiet_terminal_report.
Print Assumptions install_cache_keeps_exact_charge.
Print Assumptions refusal_keeps_resident_charge.
Print Assumptions signed_stage_needs_current_births.
