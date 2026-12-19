(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The predecessor has already checked root reachability and unique directory
   parents. Read the destination's path to the root under that same custody. *)
Fixpoint movable (source : nat) (parents : list nat) : bool :=
  match parents with [] => true | p :: ps => negb (source =? p) && movable source ps end.

Lemma admitted_path_cannot_contain_source source path :
  movable source path = true <-> ~ In source path.
Proof.
  induction path as [|p ps IH]; simpl.
  - tauto.
  - rewrite andb_true_iff, negb_true_iff, Nat.eqb_neq, IH. intuition congruence.
Qed.

(* Paths rooted below the moved directory keep their below-source prefix.
   Replacing the ancestor suffix cannot introduce a repeated ancestor if
   the new verified path contains none of the moved subtree. *)
Definition disjoint (a b : list nat) := forall n, In n a -> ~ In n b.

Lemma join_disjoint_paths a b : NoDup a -> NoDup b -> disjoint a b -> NoDup (a ++ b).
Proof.
  intros A B. induction A as [|x xs N U IH]; intro D; simpl; auto.
  constructor.
  - rewrite in_app_iff. intros [I|I]; [auto|apply (D x); simpl; auto].
  - apply IH. intros n I. apply D. simpl. auto.
Qed.

Theorem moving_subtree_keeps_its_prefix prefix source destination :
  NoDup (prefix ++ [source]) -> NoDup destination ->
  disjoint prefix destination -> movable source destination = true ->
  NoDup ((prefix ++ [source]) ++ destination).
Proof.
  intros P R D H. apply join_disjoint_paths; auto.
  intros n I. apply in_app_iff in I as [I|I]; [now apply D|].
  simpl in I. destruct I as [<-|[]]. now apply admitted_path_cannot_contain_source.
Qed.

Definition parent_counts (cross : bool) (old new : nat) : nat * nat :=
  if cross then (pred old, S new) else (old, new).

Theorem counts_transfer_only_on_crossing old new : 3 <= old ->
  2 <= fst (parent_counts true old new) /\
  fst (parent_counts true old new) + snd (parent_counts true old new) = old + new /\
  parent_counts false old new = (old, new).
Proof. intros H. destruct old as [|n]; [lia|].
  change (2 <= n /\ n + S new = S n + new /\ (S n, new) = (S n, new)).
  split; [lia|]. split; [now rewrite Nat.add_succ_r|reflexivity].
Qed.

Record Graph := graph {
  identity : nat; parent : nat; children : list nat;
  inode_version : nat; table_version : nat
}.
Definition planned (next target : nat) (old : Graph) :=
  graph (identity old) target (children old) next next.
Definition select (exact : bool) (old staged : Graph) := if exact then staged else old.

Theorem selecting_exact_move_keeps_subtree generation target old :
  let next := select true old (planned generation target old) in
  identity next = identity old /\ parent next = target /\ children next = children old /\
  inode_version next = table_version next.
Proof. simpl; auto. Qed.

Theorem nonmatching_move_cannot_replace_predecessor old staged :
  select false old staged = old.
Proof. reflexivity. Qed.

Print Assumptions admitted_path_cannot_contain_source.
Print Assumptions moving_subtree_keeps_its_prefix.
Print Assumptions counts_transfer_only_on_crossing.
Print Assumptions selecting_exact_move_keeps_subtree.
Print Assumptions nonmatching_move_cannot_replace_predecessor.
