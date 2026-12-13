(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia Sorting.Permutation Sorting.Sorted.
Require NativeMoveAccounting.
Import ListNotations.
Import NativeMoveAccounting.

(* One already verified manifest leaf can contain both scoped namespace
   keys. 'nat' stands for their total order and the full reference identity.
   Assume both keys are in this leaf's authenticated interval and that cost
   is the exact additive encoded size per row in this leaf representation.
   Neither an interval proof nor a compression or restart layout lives here. *)
Definition ordered (a b : nat * nat) := fst a < fst b.

Fixpoint put (row : nat * nat) (xs : entries) : entries :=
  match xs with
  | [] => [row]
  | x :: tail =>
      if fst row <? fst x then row :: xs else x :: put row tail
  end.

Lemma put_reorders row xs : Permutation (row :: xs) (put row xs).
Proof.
  induction xs as [|x tail IH]; cbn [put]; [reflexivity|].
  destruct (fst row <? fst x); [reflexivity|].
  eapply Permutation_trans; [apply perm_swap|now apply perm_skip].
Qed.

Lemma put_keeps_order row xs : StronglySorted ordered xs ->
  lookup (fst row) xs = None -> StronglySorted ordered (put row xs).
Proof.
  intros Sorted. induction Sorted as [|x xs Tail IH Head]; intro Vacant.
  - cbn [put]. repeat constructor.
  - destruct x as [k v]. change ((if fst row =? fst (k,v) then Some (snd (k,v)) else lookup (fst row) xs) = None) in Vacant.
    destruct (fst row =? fst (k,v)) eqn:E; [discriminate|].
    apply Nat.eqb_neq in E. cbn [put].
    destruct (fst row <? fst (k,v)) eqn:L.
    + constructor; [now constructor|]. constructor; [now apply Nat.ltb_lt in L|].
      eapply Forall_impl; [|exact Head]. unfold ordered in *. intros a A.
      apply Nat.ltb_lt in L. lia.
    + constructor; [now apply IH|].
      eapply Permutation_Forall; [apply put_reorders|].
      constructor; [unfold ordered; apply Nat.ltb_ge in L; lia|exact Head].
Qed.

Lemma without_keeps_order name xs : StronglySorted ordered xs ->
  StronglySorted ordered (without name xs).
Proof.
  intro Sort. induction Sort as [|x xs Tail IH Head]; [constructor|].
  unfold without in *. cbn [filter]. destruct (negb (name =? fst x)); auto.
  constructor; [exact IH|]. apply Forall_forall. intros y InY.
  apply filter_In in InY as [InY _]. rewrite Forall_forall in Head. exact (Head y InY).
Qed.

Fixpoint row_bytes (cost : nat * nat -> nat) (xs : entries) : nat :=
  match xs with [] => 0 | x :: tail => cost x + row_bytes cost tail end.

Definition plan_leaf (cost : nat * nat -> nat) overhead capacity pages
    selected expected_source expected_dest source dest inode (xs : entries) : option entries :=
  if (selected =? expected_source) && (selected =? expected_dest) && (1 <=? pages)
  then match lookup source xs, lookup dest xs with
       | Some found, None =>
           if inode =? found then
             let next := put (dest, inode) (without source xs) in
             if overhead + row_bytes cost next <=? capacity then Some next else None
           else None
       | _, _ => None
       end
  else None.

Theorem leaf_plan_exact cost overhead capacity pages sel src_binding dst_binding src dst ino xs ys :
  plan_leaf cost overhead capacity pages sel src_binding dst_binding src dst ino xs = Some ys ->
  sel = src_binding /\ sel = dst_binding /\ 1 <= pages /\
  lookup src xs = Some ino /\ lookup dst xs = None /\
  ys = put (dst, ino) (without src xs) /\ overhead + row_bytes cost ys <= capacity.
Proof.
  unfold plan_leaf. destruct (_ && _ && _) eqn:Bound; [|discriminate].
  apply andb_true_iff in Bound as [Both Pages]. apply andb_true_iff in Both as [S D].
  apply Nat.eqb_eq in S, D. apply Nat.leb_le in Pages.
  destruct (lookup src xs) as [found|] eqn:Source; [|discriminate].
  destruct (lookup dst xs) as [occupied|] eqn:Dest; [discriminate|].
  destruct (ino =? found) eqn:I; [|discriminate]. apply Nat.eqb_eq in I; subst found.
  destruct (_ <=? capacity) eqn:Fit; [|discriminate]. apply Nat.leb_le in Fit.
  intros [= <-]. tauto.
Qed.

Theorem leaf_plan_keeps_order cost overhead cap pages sel es ed src dst ino xs ys :
  StronglySorted ordered xs ->
  plan_leaf cost overhead cap pages sel es ed src dst ino xs = Some ys ->
  StronglySorted ordered ys.
Proof.
  intros Sort Plan. apply leaf_plan_exact in Plan as [_ [_ [_ [S [D [-> _]]]]]].
  apply put_keeps_order; [now apply without_keeps_order|]. simpl.
  rewrite without_other; [exact D|congruence].
Qed.

Theorem leaf_plan_exact_delta cost overhead cap pages sel es ed src dst ino xs ys :
  NoDup (map fst xs) ->
  plan_leaf cost overhead cap pages sel es ed src dst ino xs = Some ys ->
  Permutation xs ((src, ino) :: without src xs) /\
  Permutation ys ((dst, ino) :: without src xs) /\
  length ys = length xs /\ Permutation (map snd ys) (map snd xs).
Proof.
  intros Unique Plan. apply leaf_plan_exact in Plan as [_ [_ [_ [S [_ [-> _]]]]]].
  pose proof (once_removed src ino xs Unique S) as Removed. split; [exact Removed|].
  pose proof (put_reorders (dst, ino) (without src xs)) as Inserted.
  split; [now symmetry|]. split.
  - apply Permutation_length in Removed, Inserted. cbn in *. lia.
  - eapply Permutation_trans.
    + apply Permutation_map. symmetry; exact Inserted.
    + cbn. change (Permutation (map snd ((src, ino) :: without src xs)) (map snd xs)).
      apply Permutation_map. now symmetry.
Qed.

Theorem leaf_plan_overflow_refuses cost overhead cap pages sel es ed src dst ino xs :
  cap < overhead + row_bytes cost (put (dst, ino) (without src xs)) ->
  plan_leaf cost overhead cap pages sel es ed src dst ino xs = None.
Proof.
  intro Over. destruct (plan_leaf cost overhead cap pages sel es ed src dst ino xs) eqn:P;
    [apply leaf_plan_exact in P as [_ [_ [_ [_ [_ [-> Fit]]]]]]; lia|reflexivity].
Qed.

Definition sample_cost (row : nat * nat) := if fst row =? 8 then 7 else 2.
Example single_replacement_leaf :
  plan_leaf sample_cost 1 10 1 9 9 9 2 8 19 [(2,19);(4,17)] = Some [(4,17);(8,19)].
Proof. reflexivity. Qed.
Example equal_row_count_does_not_fit :
  plan_leaf sample_cost 1 9 1 9 9 9 2 8 19 [(2,19);(4,17)] = None.
Proof. reflexivity. Qed.
Example stale_same_leaf_refuses :
  plan_leaf sample_cost 1 10 1 9 9 8 2 8 19 [(2,19);(4,17)] = None.
Proof. reflexivity. Qed.
