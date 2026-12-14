(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.

(* The ordinary catalog owner is detached. Its claim excludes another live
   owner even if the default filesystem does not exist. *)
Definition destroy_preflight claimed authenticated quiescent leaf :=
  claimed && authenticated && quiescent && leaf.

Definition select_destroy claimed authenticated quiescent leaf
    (admitted recovered : nat) :=
  destroy_preflight claimed authenticated quiescent leaf && Nat.eqb admitted recovered.

Theorem no_claim_no_destroy authenticated quiescent leaf admitted recovered :
  select_destroy false authenticated quiescent leaf admitted recovered = false.
Proof. reflexivity. Qed.

Theorem destroy_requires_authenticated_quiescent_leaf claimed auth quiet leaf admitted recovered :
  select_destroy claimed auth quiet leaf admitted recovered = true ->
  auth = true /\ quiet = true /\ leaf = true /\ admitted = recovered.
Proof.
  unfold select_destroy, destroy_preflight.
  repeat rewrite andb_true_iff. rewrite Nat.eqb_eq. tauto.
Qed.

(* A mounted owner supplies the exclusive claim, not authentication for a
   different detached filesystem selected through the shared catalog. *)
Theorem live_owner_still_requires_detached_authentication quiet leaf admitted recovered :
  select_destroy true false quiet leaf admitted recovered = false.
Proof. reflexivity. Qed.

Definition remove_selected {Root : Type} (previous : nat -> option Root)
    (admitted recovered : nat) (selectable : bool) :=
  fun id => if selectable && Nat.eqb admitted recovered && Nat.eqb id recovered
    then None else previous id.

Theorem remove_selected_preserves_sibling {Root : Type} (previous : nat -> option Root)
    admitted recovered selectable id :
  id <> admitted -> remove_selected previous admitted recovered selectable id = previous id.
Proof.
  intros H. unfold remove_selected.
  destruct selectable, (Nat.eqb admitted recovered) eqn:A, (Nat.eqb id recovered) eqn:I;
    cbn; try reflexivity.
  apply Nat.eqb_eq in A, I. congruence.
Qed.

Print Assumptions no_claim_no_destroy.
Print Assumptions destroy_requires_authenticated_quiescent_leaf.
Print Assumptions live_owner_still_requires_detached_authentication.
Print Assumptions remove_selected_preserves_sibling.
