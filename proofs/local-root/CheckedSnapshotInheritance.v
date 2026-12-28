(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.

(* The cold sample covers both sides and the complete named membership.
   A prepared successor is useful only if that exact root gets selected. *)
Definition seal (authenticated exact_names exact_catalog typed : bool) :=
  authenticated && exact_names && exact_catalog && typed.
Definition inherit (continuity authority : bool) (anchor : nat)
    (future : option nat) (selected : nat) :=
  continuity && authority &&
  ((anchor =? selected) || match future with Some n => n =? selected | None => false end).

Theorem no_witness_from_a_subset a n t : seal a n false t = false.
Proof. unfold seal. now rewrite andb_false_r. Qed.
Theorem lineage_transition_invalidates a base future selected :
  inherit false a base future selected = false.
Proof. reflexivity. Qed.
Theorem cannot_inherit_from_unselected_successor authorized base next live :
  base <> live -> next <> live ->
  inherit true authorized base (Some next) live = false.
Proof.
  intros H Hnext. apply Nat.eqb_neq in H. apply Nat.eqb_neq in Hnext.
  unfold inherit. rewrite H, Hnext. now destruct authorized.
Qed.
Theorem exact_selected_successor base next : inherit true true base (Some next) next = true.
Proof. unfold inherit. rewrite Nat.eqb_refl. now destruct (base =? next). Qed.
