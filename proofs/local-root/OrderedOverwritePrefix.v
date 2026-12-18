(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require FreshFileSharedPrepare.
Import ListNotations.

(* Precise generation arithmetic only. File identities, exact encoded
   bytes, and observed owner/append tokens come from the caller. *)
Definition pair_dependencies (left_leaf left_manifest right_leaf right_manifest : nat) other :=
  [left_leaf; left_manifest; right_leaf; right_manifest] ++ other.

Lemma two_manifests_bind_their_own_leaf
    first left_leaf left_manifest right_leaf right_manifest other :
  firstn 4 (FreshFileSharedPrepare.numbered first
      (pair_dependencies left_leaf left_manifest right_leaf right_manifest other)) =
  [(left_leaf, first); (left_manifest, S first);
   (right_leaf, S (S first)); (right_manifest, S (S (S first)))].
Proof. reflexivity. Qed.

Theorem reopened_owner_cannot_rejoin_quote old live :
  FreshFileSharedPrepare.owner old <> FreshFileSharedPrepare.owner live ->
  FreshFileSharedPrepare.same_frontier old live = false.
Proof.
  intro H. apply Nat.eqb_neq in H. unfold FreshFileSharedPrepare.same_frontier.
  now rewrite H.
Qed.

Theorem intervening_receipt_cannot_rejoin_quote old live :
  FreshFileSharedPrepare.next_generation old <> FreshFileSharedPrepare.next_generation live ->
  FreshFileSharedPrepare.same_frontier old live = false.
Proof.
  intro H. apply Nat.eqb_neq in H. unfold FreshFileSharedPrepare.same_frontier.
  rewrite H, andb_false_r. reflexivity.
Qed.

Print Assumptions two_manifests_bind_their_own_leaf.
Print Assumptions reopened_owner_cannot_rejoin_quote.
Print Assumptions intervening_receipt_cannot_rejoin_quote.
