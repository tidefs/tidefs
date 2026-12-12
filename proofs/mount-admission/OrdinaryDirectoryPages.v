(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Sorting.Sorted Lia.
Import ListNotations.

(* Names are ranked by the bytewise name order. Pages stand for already
   receipt-, key-, owner- and birth-checked objects. The kernel traversal
   additionally checks the pivot, depth bound and unique page keys. *)
Inductive Page :=
| Leaf (names : list nat)
| Branch (left right : Page) (rank height : nat).

Fixpoint project (p : Page) : list nat :=
  match p with Leaf xs => xs | Branch l r _ _ => project l ++ project r end.
Fixpoint depth (p : Page) : nat :=
  match p with Leaf _ => 1 | Branch l r _ _ => S (Nat.max (depth l) (depth r)) end.

Inductive valid : Page -> Prop :=
| ValidLeaf : forall names, names <> [] -> StronglySorted lt names -> valid (Leaf names)
| ValidBranch : forall l r rank height,
    valid l -> valid r -> (forall a b, In a (project l) -> In b (project r) -> a < b) ->
    rank = length (project l) + length (project r) ->
    height = S (Nat.max (depth l) (depth r)) ->
    valid (Branch l r rank height).

Lemma strict_append xs ys :
  StronglySorted lt xs -> StronglySorted lt ys ->
  (forall a b, In a xs -> In b ys -> a < b) -> StronglySorted lt (xs ++ ys).
Proof.
  intros X Y. induction X as [|a xs Sorted IH All]; simpl; intros Range; auto.
  constructor.
  - apply IH. intros x y X Y'. apply Range; [now right | exact Y'].
  - apply Forall_app. split; [exact All |].
    apply Forall_forall. intros x X. apply Range; [now left | exact X].
Qed.

Theorem admitted_page_projects_sorted p : valid p -> StronglySorted lt (project p).
Proof. induction 1; simpl; auto using strict_append. Qed.

Theorem branch_rank_and_height_are_exact l r rank height :
  valid (Branch l r rank height) ->
  rank = length (project (Branch l r rank height)) /\
  depth l < height /\ depth r < height.
Proof.
  inversion 1; subst; simpl. rewrite app_length. split; [reflexivity |].
  pose proof (Nat.le_max_l (depth l) (depth r)).
  pose proof (Nat.le_max_r (depth l) (depth r)). lia.
Qed.

Theorem admitted_directory_has_no_duplicate_names p : valid p -> NoDup (project p).
Proof.
  intros H. apply admitted_page_projects_sorted in H. induction H; constructor; auto.
  intro Found. rewrite Forall_forall in H0. specialize (H0 _ Found). lia.
Qed.
