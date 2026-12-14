(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.

(* Discovery supplies the distinct reachable UUIDs of the requested name.
   An ambiguous request must not execute either owner's mutation. *)
Definition live_snapshot_root_mutation {Owner State : Type}
    (owners : list Owner) (mutate : Owner -> State -> State) (state : State) : State :=
  match owners with
  | [owner] => mutate owner state
  | _ => state
  end.

Theorem ambiguous_snapshot_mutation_preserves_state {Owner State : Type}
    (first second : Owner) other mutate (state : State) :
  live_snapshot_root_mutation (first :: second :: other) mutate state = state.
Proof. reflexivity. Qed.

Theorem unique_snapshot_mutation_uses_exact_owner {Owner State : Type}
    (owner : Owner) mutate (state : State) :
  live_snapshot_root_mutation [owner] mutate state = mutate owner state.
Proof. reflexivity. Qed.

(* A manual prune may remove multiple entries, but only from the selected
   inventory. No policy is applied before name-only owner resolution. *)
Definition live_snapshot_prune {Owner Snapshot : Type}
    (same_owner : Owner -> Owner -> bool) (owners : list Owner)
    (keep : Snapshot -> bool) (inventory : Owner -> list Snapshot) :=
  live_snapshot_root_mutation owners
    (fun selected current owner =>
      if same_owner selected owner then filter keep (current owner) else current owner)
    inventory.

Theorem ambiguous_prune_preserves_inventories {Owner Snapshot : Type}
    same_owner (first second : Owner) other keep (inventory : Owner -> list Snapshot) :
  live_snapshot_prune same_owner (first :: second :: other) keep inventory = inventory.
Proof. reflexivity. Qed.

Theorem unique_prune_preserves_a_different_inventory {Owner Snapshot : Type}
    same_owner (selected other : Owner) keep (inventory : Owner -> list Snapshot) :
  same_owner selected other = false ->
  live_snapshot_prune same_owner [selected] keep inventory other = inventory other.
Proof. intro different; unfold live_snapshot_prune; simpl; now rewrite different. Qed.

Definition manual_prune_candidate (selected regular held : bool) :=
  selected && regular && negb held.

Theorem held_snapshot_cannot_be_a_manual_prune_candidate selected regular :
  manual_prune_candidate selected regular true = false.
Proof. now destruct selected, regular. Qed.

Theorem non_snapshot_cannot_be_a_manual_prune_candidate selected held :
  manual_prune_candidate selected false held = false.
Proof. now destruct selected. Qed.

(* Each successful deletion publishes its own root. A failed operation may
   have published, but has not confirmed completion to the caller. *)
Fixpoint completed_prune_prefix {Name : Type} (outcomes : list (Name * bool)) : list Name :=
  match outcomes with
  | (name, true) :: later => name :: completed_prune_prefix later
  | _ => []
  end.

Theorem interrupted_prune_reports_only_completed_deletions {Name : Type}
    (completed : list Name) (failed : Name) (later : list (Name * bool)) :
  completed_prune_prefix
    (map (fun name => (name, true)) completed ++ (failed, false) :: later) = completed.
Proof. induction completed; simpl; congruence. Qed.

(* With no targets, the carrier may report inventory only after checking
   agreement of its retained entries with the Pool catalog and typed roots. *)
Definition live_noop_prune_report {Entry : Type}
    (authority_agrees : bool) (retained : list Entry) : option (list Entry) :=
  if authority_agrees then Some retained else None.

Theorem inconsistent_noop_prune_does_not_report {Entry : Type} (retained : list Entry) :
  live_noop_prune_report false retained = None.
Proof. reflexivity. Qed.

(* The qualified request takes the selected mount, not the primary engine.
   Recheck its identity and writability before entering the bookmark edit. *)
Definition live_bookmark_edit {State : Type}
    (requested : nat) (mounted : option nat) (writable : bool)
    (edit : State -> State) (before : nat -> State) (dataset : nat) : State :=
  match mounted with
  | Some owner =>
      if Nat.eqb requested owner && writable && Nat.eqb requested dataset
      then edit (before dataset) else before dataset
  | None => before dataset
  end.

Theorem qualified_bookmark_never_changes_a_sibling {State : Type}
    requested mounted writable edit (before : nat -> State) sibling :
  Nat.eqb requested sibling = false ->
  live_bookmark_edit requested mounted writable edit before sibling = before sibling.
Proof.
  intro different. destruct mounted; cbn; [now rewrite different, andb_false_r|reflexivity].
Qed.

Theorem qualified_bookmark_requires_exact_writable_mount {State : Type}
    requested mounted writable edit (before : nat -> State) dataset :
  live_bookmark_edit requested mounted writable edit before dataset <> before dataset ->
  exists owner, mounted = Some owner /\ Nat.eqb requested owner = true /\ writable = true.
Proof.
  destruct mounted as [owner|]; cbn; [|congruence].
  destruct (Nat.eqb requested owner) eqn:identity; cbn; [|congruence].
  destruct writable; cbn; [|congruence].
  intros _. exists owner. repeat split; assumption || reflexivity.
Qed.

Print Assumptions qualified_bookmark_never_changes_a_sibling.
Print Assumptions qualified_bookmark_requires_exact_writable_mount.
