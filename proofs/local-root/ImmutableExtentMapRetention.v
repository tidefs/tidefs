(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Authenticated predecessor entries resolve to immutable objects. At this
   level the key is modeled by its domain and exact preimage: a real deployment
   needs collision resistance and the existing Pool receipt/read checks. *)
Section ExtentMapRetention.
  Context {dataset inode body : Type}.
  Definition key := (dataset * inode * nat * body)%type.
  Variable scope : dataset.
  Variable live : inode -> body.
  Variable predecessor_birth : inode -> nat.
  Variable predecessor_transaction : nat.
  Variable contains_exact : key -> bool.
  Variable selected : nat.

  Definition previous_key (i : inode) : key :=
    (scope, i, predecessor_birth i, live i).
  Definition fresh_key (i : inode) : key := (scope, i, selected, live i).
  Definition can_retain i : bool :=
    (0 <? predecessor_birth i) && (predecessor_birth i <=? predecessor_transaction)
      && contains_exact (previous_key i).
  Definition reference i := if can_retain i then previous_key i else fresh_key i.
  Definition stages i := negb (can_retain i).

  Theorem retained_reference_has_exact_predecessor_and_older_birth i :
    predecessor_transaction < selected -> stages i = false ->
    contains_exact (reference i) = true /\
    exists birth, 0 < birth < selected /\ reference i = (scope, i, birth, live i).
  Proof.
    intros Before NotStaged. unfold stages in NotStaged.
    apply negb_false_iff in NotStaged.
    unfold reference. rewrite NotStaged. unfold can_retain in NotStaged.
    repeat rewrite andb_true_iff in NotStaged.
    destruct NotStaged as [[Positive Older] Match].
    apply Nat.ltb_lt in Positive. apply Nat.leb_le in Older.
    split; [exact Match|]. exists (predecessor_birth i). split; [lia|reflexivity].
  Qed.

  Theorem absent_exact_predecessor_forces_current_birth i :
    contains_exact (previous_key i) = false -> stages i = true /\
    reference i = (scope, i, selected, live i).
  Proof.
    intro Absent. assert (can_retain i = false) as NoReuse.
    { unfold can_retain. now rewrite Absent, andb_false_r. }
    unfold stages, reference. now rewrite NoReuse.
  Qed.

  (* Metadata retirement operates on reachability, not the age of an object.
     `protected_elsewhere` includes retained snapshot/predecessor authority
     when it is not also part of the selected successor. *)
  Variable successor protected_elsewhere : list key.
  Definition eligible k := ~ In k successor /\ ~ In k protected_elsewhere.

  Theorem selected_or_snapshot_extent_is_not_eligible k :
    In k successor \/ In k protected_elsewhere -> ~ eligible k.
  Proof. unfold eligible. tauto. Qed.

  Theorem two_owners_cannot_share_one_bound_reference i j :
    reference i = reference j -> i = j.
  Proof.
    unfold reference, previous_key, fresh_key.
    destruct (can_retain i), (can_retain j); congruence.
  Qed.
End ExtentMapRetention.
