(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The generation summarizes the bounded comparison footprint. A trial
   result is not a reservation or a selectable grant. *)
Inductive evidence := ReadTrial | MoveComparison (generation : nat) (pays : bool).

Definition fresh_move current sample :=
  match sample with
  | ReadTrial => false
  | MoveComparison captured pays => (captured =? current) && pays
  end.

Record move_checks := MoveChecks {
  exact_predecessor : bool;
  unchanged_protection : bool;
  overlap_reserved : bool;
  reserves_preserved : bool
}.

Definition may_stage current sample c :=
  fresh_move current sample && exact_predecessor c &&
  unchanged_protection c && overlap_reserved c && reserves_preserved c.

Definition may_select current sample c destination_verified retirement_debt_ready :=
  may_stage current sample c && destination_verified && retirement_debt_ready.

Theorem selection_requires_current_authority_and_funded_overlap current sample c dst debt :
  may_select current sample c dst debt = true ->
  sample = MoveComparison current true /\ exact_predecessor c = true /\
  unchanged_protection c = true /\ overlap_reserved c = true /\
  reserves_preserved c = true /\ dst = true /\ debt = true.
Proof.
  destruct sample; unfold may_select, may_stage, fresh_move; simpl; [discriminate|].
  rewrite !andb_true_iff, Nat.eqb_eq. intros H.
  assert (generation = current /\ pays = true) as [-> ->] by tauto.
  tauto.
Qed.

Example a_fast_trial_does_not_supply_durable_move_payback :
  may_select 4 ReadTrial (MoveChecks true true true true) true true = false.
Proof. reflexivity. Qed.

Example a_changed_incumbent_blocks_an_already_verified_destination :
  may_select 5 (MoveComparison 4 true) (MoveChecks true true true true) true true = false.
Proof. reflexivity. Qed.

(* Ordinary reclaim, not the mover, verifies the last use of the old
   birth. The scan covers durable reachability and the live custody join. *)
Definition may_release_source selected_successor exact_debt unreachable custody_ended :=
  selected_successor && exact_debt && unreachable && custody_ended.

Theorem source_reuse_requires_selected_debt_and_ended_custody s d u j :
  may_release_source s d u j = true ->
  s = true /\ d = true /\ u = true /\ j = true.
Proof. unfold may_release_source. rewrite !andb_true_iff. tauto. Qed.

Example a_selected_move_cannot_release_an_extent_with_a_reader :
  may_release_source true true true false = false.
Proof. reflexivity. Qed.

Print Assumptions selection_requires_current_authority_and_funded_overlap.
Print Assumptions source_reuse_requires_selected_debt_and_ended_custody.
