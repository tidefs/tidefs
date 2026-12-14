(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool PeanoNat.

(* Inventory identity and physical adjacency are checked before this
   decision; intact represents the selected receipt's length and digest. *)
Definition select (receipt current : nat) (adjacent : option nat)
    (prepare : bool) (intact : nat -> bool) : option nat :=
  let candidate := if current <? receipt then Some current else
    if prepare && (receipt <? current) then
      match adjacent with
      | Some root => if S root =? receipt then Some root else None
      | None => None
      end else None in
  match candidate with
  | Some root => if intact root then Some root else None
  | None => None
  end.

Theorem newer_unselected_root_cannot_hide_exact_selected_pair r current intact :
  S r < current -> intact r = true ->
  select (S r) current (Some r) true intact = Some r.
Proof.
  intros H E. unfold select; cbn [andb].
  rewrite (proj2 (Nat.ltb_ge _ _) (Nat.lt_le_incl _ _ H)).
  now rewrite (proj2 (Nat.ltb_lt _ _) H), Nat.eqb_refl, E.
Qed.

Theorem damaged_selected_pair_does_not_fall_back r current intact :
  S r < current -> intact r = false ->
  select (S r) current (Some r) true intact = None.
Proof.
  intros H E. unfold select; cbn [andb].
  rewrite (proj2 (Nat.ltb_ge _ _) (Nat.lt_le_incl _ _ H)).
  now rewrite (proj2 (Nat.ltb_lt _ _) H), Nat.eqb_refl, E.
Qed.

Theorem unpaired_older_root_cannot_replace_selected_pair r receipt current intact :
  receipt < current -> S r <> receipt ->
  select receipt current (Some r) true intact = None.
Proof.
  intros H E. unfold select; cbn [andb].
  rewrite (proj2 (Nat.ltb_ge _ _) (Nat.lt_le_incl _ _ H)).
  now rewrite (proj2 (Nat.ltb_lt _ _) H), (proj2 (Nat.eqb_neq _ _) E).
Qed.
Theorem unanimous_older_selectors_do_not_authorize_recovery r current intact :
  S r < current -> select (S r) current (Some r) false intact = None.
Proof.
  intros H. unfold select.
  now rewrite (proj2 (Nat.ltb_ge _ _) (Nat.lt_le_incl _ _ H)).
Qed.
Print Assumptions unanimous_older_selectors_do_not_authorize_recovery.
Print Assumptions newer_unselected_root_cannot_hide_exact_selected_pair.
Print Assumptions damaged_selected_pair_does_not_fall_back.
Print Assumptions unpaired_older_root_cannot_replace_selected_pair.

(* An offline support bundle observes the current selection, not the serving
   recovery path. Bootstrap metadata is never a composition generation. *)
Definition diagnostic_generation (retained_exported : bool)
    (checked_current : option nat) : option nat :=
  if retained_exported then
    match checked_current with
    | Some (S n) => Some (S n)
    | _ => None
    end
  else None.

Theorem diagnostic_generation_requires_checked_current retained observed reported :
  diagnostic_generation retained observed = Some reported ->
  retained = true /\ observed = Some reported /\ 0 < reported.
Proof.
  destruct retained, observed as [[|n]|]; simpl; try discriminate.
  intros [= <-]. repeat split; auto with arith.
Qed.

Print Assumptions diagnostic_generation_requires_checked_current.

(* Discovery can describe missing members and agreed encryption without
   opening the Store. Keyless inspection cannot read encrypted composition. *)
Definition may_inspect_composition exported complete encrypted :=
  andb (andb exported complete) (negb encrypted).

Theorem incomplete_roster_does_not_attempt_inspection exported encrypted :
  may_inspect_composition exported false encrypted = false.
Proof. now destruct exported. Qed.

Theorem encrypted_roster_does_not_attempt_keyless_inspection exported complete :
  may_inspect_composition exported complete true = false.
Proof. now destruct exported, complete. Qed.

Print Assumptions incomplete_roster_does_not_attempt_inspection.
Print Assumptions encrypted_roster_does_not_attempt_keyless_inspection.

(* An interrupted lifecycle publication may leave an otherwise complete
   roster with different records. Discovery must stop before custody. *)
Definition diagnostic_store_inspection exported complete encrypted lifecycle_agrees layout_valid :=
  andb (andb (may_inspect_composition exported complete encrypted) lifecycle_agrees) layout_valid.

Theorem diagnostic_inspection_requires_lifecycle_agreement exported complete encrypted agrees valid :
  diagnostic_store_inspection exported complete encrypted agrees valid = true -> agrees = true.
Proof. unfold diagnostic_store_inspection. rewrite !Bool.andb_true_iff. tauto. Qed.

Theorem invalid_selected_layout_does_not_attempt_inspection exported complete encrypted agrees :
  diagnostic_store_inspection exported complete encrypted agrees false = false.
Proof. unfold diagnostic_store_inspection. apply Bool.andb_false_r. Qed.

Print Assumptions diagnostic_inspection_requires_lifecycle_agreement.
Print Assumptions invalid_selected_layout_does_not_attempt_inspection.

(* Store inspection needs an agreeing label TXG. Segment-format scans
   have a separate rule for selecting among checked root records. *)
Definition diagnostic_store_txg_admitted otherwise_admitted oldest newest :=
  andb otherwise_admitted (Nat.eqb oldest newest).

Theorem diagnostic_store_inspection_requires_agreeing_txg admitted oldest newest :
  diagnostic_store_txg_admitted admitted oldest newest = true -> oldest = newest.
Proof.
  unfold diagnostic_store_txg_admitted. rewrite Bool.andb_true_iff.
  intros [_ Agrees]. now apply Nat.eqb_eq in Agrees.
Qed.

Print Assumptions diagnostic_store_inspection_requires_agreeing_txg.
