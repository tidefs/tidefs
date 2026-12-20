(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Lia.
Import ListNotations.

(* The CLI partitions sorted owner identities into nonempty batches of at
   most four. Each batch joins before the next launches; the caller consumes
   the results in launch order, even when replies finish out of order. *)
Fixpoint windows {A : Type} (fuel : nat) (owners : list A) : list (list A) :=
  match fuel, owners with
  | S remaining, _ :: _ => firstn 4 owners :: windows remaining (skipn 4 owners)
  | _, _ => []
  end.

Theorem no_batch_exceeds_four {A : Type} fuel (owners : list A) batch :
  In batch (windows fuel owners) -> length batch <= 4.
Proof.
  revert owners. induction fuel as [|fuel IH]; intros [|owner rest] Included;
    try contradiction.
  destruct Included as [<- | Later].
  - rewrite firstn_length. apply Nat.le_min_l.
  - apply (IH (skipn 4 (owner :: rest))). exact Later.
Qed.

Theorem joining_in_launch_order_preserves_owners {A : Type} fuel (owners : list A) :
  length owners <= fuel -> concat (windows fuel owners) = owners.
Proof.
  revert owners. induction fuel as [|fuel IH]; intros [|owner rest] Enough;
    try reflexivity; try (simpl in Enough; lia).
  change (firstn 4 (owner :: rest) ++ concat (windows fuel (skipn 4 (owner :: rest))) = owner :: rest).
  rewrite IH.
  - apply firstn_skipn.
  - rewrite skipn_length. simpl in Enough. simpl. lia.
Qed.

(* Owner-side effects and host scheduling are outside the model. Joined
   read results have the same ordering and owner association as serial reads. *)
Theorem ordered_batch_results_match_serial {A B : Type} (read : A -> B) (owners : list A) :
  concat (map (map read) (windows (length owners) owners)) = map read owners.
Proof.
  assert (Flatten : forall batches : list (list A),
    concat (map (map read) batches) = map read (concat batches)).
  { induction batches as [|first rest IH]; simpl; [reflexivity | now rewrite IH, map_app]. }
  rewrite Flatten, joining_in_launch_order_preserves_owners; reflexivity.
Qed.

Print Assumptions no_batch_exceeds_four.
Print Assumptions joining_in_launch_order_preserves_owners.
Print Assumptions ordered_batch_results_match_serial.
