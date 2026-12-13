(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List String.

(* Path components are canonical. The selected engine and parked engines
   together enumerate all attached filesystems while the Pool lock is held.
   A property's local override and its effective inherited value can change
   only at the target and its descendants. Existing attachment modes are
   fixed until detachment. Model set and clear as the same publication rule. *)
Definition path := list string.

Fixpoint covers (target attached : path) : bool :=
  match target, attached with
  | nil, _ => true
  | _, nil => false
  | name :: rest, selected :: tail =>
      String.eqb name selected && covers rest tail
  end.

Definition may_publish (target : path) (mounted : list path) : bool :=
  negb (existsb (covers target) mounted).

Definition set_access (target : path) (mounted : list path)
    (before proposed : path -> bool) : path -> bool :=
  fun selected =>
    if may_publish target mounted && covers target selected
    then proposed selected else before selected.

Theorem blocks_live_target target mounted selected :
  In selected mounted -> covers target selected = true ->
  may_publish target mounted = false.
Proof.
  intros active ancestor. unfold may_publish.
  assert (existsb (covers target) mounted = true) as found.
  { apply existsb_exists. now exists selected. }
  now rewrite found.
Qed.

Theorem publication_preserves_all_attachment_authority target mounted before proposed selected :
  In selected mounted ->
  set_access target mounted before proposed selected = before selected.
Proof.
  intro active. unfold set_access.
  destruct (covers target selected) eqn:covered.
  - now rewrite (blocks_live_target target mounted selected active covered).
  - now rewrite andb_false_r.
Qed.

Theorem admits_after_last_affected_detach target mounted :
  (forall selected, In selected mounted -> covers target selected = false) ->
  may_publish target mounted = true.
Proof.
  intro disjoint. unfold may_publish.
  destruct (existsb (covers target) mounted) eqn:found; [| reflexivity].
  apply existsb_exists in found as [selected [active covered]].
  rewrite (disjoint selected active) in covered. discriminate.
Qed.

Print Assumptions blocks_live_target.
Print Assumptions publication_preserves_all_attachment_authority.
Print Assumptions admits_after_last_affected_detach.

(* Offline preflight inspects the persisted local entry, not the effective
   value. Only a validated change under the import claim may open a writer. *)
Definition same_local_entry (before after : option bool) :=
  match before, after with
  | None, None => true
  | Some old, Some new => Bool.eqb old new
  | _, _ => false
  end.

Definition offline_property_writer claimed validated before after :=
  claimed && validated && negb (same_local_entry before after).

Theorem unchanged_local_entry_cannot_open_writer claimed validated local :
  offline_property_writer claimed validated local local = false.
Proof. destruct local as [[]|], claimed, validated; reflexivity. Qed.

Theorem matching_inherited_value_still_installs_override inherited :
  offline_property_writer true true None (Some inherited) = true.
Proof. reflexivity. Qed.

Print Assumptions unchanged_local_entry_cannot_open_writer.
Print Assumptions matching_inherited_value_still_installs_override.
