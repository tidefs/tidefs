(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool Lia.
Import ListNotations.

(* One live owner. A row is the retained payload's dataset and byte charge;
   each cache releases only the rows it removes, including on teardown. *)
Definition row := (nat * nat)%type.
Definition used (rows : list row) := fold_right (fun x n => snd x + n) 0 rows.
Definition owned d := filter (fun x : row => fst x =? d).
Definition admit pool_limit dataset_limit d bytes rows :=
  if (used rows + bytes <=? pool_limit) &&
     (used (owned d rows) + bytes <=? dataset_limit)
  then (d, bytes) :: rows else rows.

Theorem admit_respects_both_limits p q d n rows :
  used rows <= p -> (forall ds, used (owned ds rows) <= q) ->
  used (admit p q d n rows) <= p /\
    forall ds, used (owned ds (admit p q d n rows)) <= q.
Proof.
  intros P Q. unfold admit.
  destruct ((used rows + n <=? p) && (used (owned d rows) + n <=? q)) eqn:H;
    [|auto]. apply andb_true_iff in H as [A B].
  apply Nat.leb_le in A, B. split; [simpl; lia|]. intro ds.
  change (used (if d =? ds then (d,n)::owned ds rows else owned ds rows) <= q).
  destruct (d =? ds) eqn:E; [|apply Q].
  apply Nat.eqb_eq in E. subst ds. simpl. lia.
Qed.

Theorem evict_releases_only_removed_row before after d n other :
  used (before ++ (d,n)::after) = used (before ++ after) + n /\
  (other <> d -> owned other (before ++ (d,n)::after) = owned other (before ++ after)).
Proof.
  induction before as [|[a b] rest IH]; simpl.
  - split; [lia|]. intro N. unfold owned. simpl.
    assert ((d =? other) = false) by (apply Nat.eqb_neq; congruence).
    now rewrite H.
  - destruct IH as [U O]. split; [lia|]. intro N. specialize (O N).
    unfold owned in *. simpl. now rewrite O.
Qed.
