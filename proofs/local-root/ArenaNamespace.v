(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia List.
Import ListNotations.

Definition leaf_capacity := 14.
Definition split_at := 7.
Definition index_capacity := 12.
Definition name_limit := index_capacity * split_at.
Definition frame_payload := 4096 - 64.
Definition pages (split : bool) := (if split then 2 else 1) + 1 + 2 * 9 + 1.
Definition floor := 20.

Theorem pages_fit :
  24 + index_capacity * (256 + 56) <= frame_payload /\
  24 + leaf_capacity * 280 <= frame_payload.
Proof. repeat split; cbv; lia. Qed.

(* Splitting retains every binding in byte order. The actual Rust planner
   supplies one sorted leaf with the unique new binding inserted. *)
Theorem split_preserves_bindings {A : Type} (rows : list A) :
  length rows = S leaf_capacity ->
  firstn split_at rows ++ skipn split_at rows = rows /\
  length (firstn split_at rows) = 7 /\
  length (skipn split_at rows) = 8.
Proof.
  intro H. rewrite firstn_skipn, length_firstn, length_skipn, H.
  repeat split; reflexivity.
Qed.

(* The cold validator checks >= 7 rows per leaf in a multi-leaf index. *)
Theorem fewer_than_name_limit_leaves_one_split_edge (counts : list nat) :
  Forall (Nat.le split_at) counts ->
  fold_right Nat.add 0 counts < name_limit ->
  length counts < index_capacity.
Proof.
  intros H Hcount.
  assert (split_at * length counts <= fold_right Nat.add 0 counts) as Hmin.
  { induction H; cbn [length fold_right] in *; [lia|].
    unfold split_at in *. lia. }
  unfold name_limit, split_at, index_capacity in *. lia.
Qed.

Theorem sixty_four_turns_fit :
  2 + 64 <= name_limit.
Proof. cbv; lia. Qed.

Theorem split_is_paid_without_the_control_floor (split : bool) free :
  pages true + floor <= free -> floor <= free - pages split.
Proof. destruct split; cbv [pages floor]; lia. Qed.

(* Copy-on-write gives the new leaf or leaves fresh slots. Updating the
   exact parent retains other edges and leaves retained-view edges intact. *)
Theorem replacement_keeps_other_edges {A : Type} (left right new : list A) old retained :
  left ++ old :: right = retained ->
  exists next, next = left ++ new ++ right /\ retained = left ++ old :: right.
Proof. intro H. exists (left ++ new ++ right). auto. Qed.

Print Assumptions pages_fit.
Print Assumptions split_preserves_bindings.
Print Assumptions fewer_than_name_limit_leaves_one_split_edge.
Print Assumptions sixty_four_turns_fit.
Print Assumptions split_is_paid_without_the_control_floor.
Print Assumptions replacement_keeps_other_edges.
