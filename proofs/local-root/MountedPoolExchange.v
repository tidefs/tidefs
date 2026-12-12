(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One verified refill has already accounted for any local replacement.
   A single cold sibling entry must cover the entire remaining growth.
   The exchange transfers funded bytes before releasing any surplus.
   Other includes all other partitions' data, not free bytes. *)
Record charges := Charges { requester : nat; donor : nat; other : nat }.
Definition used c := requester c + donor c + other c.
Definition exchange c growth victim limit repeated cold :=
  if repeated && cold && (growth <=? victim) &&
     (requester c + growth <=? limit) &&
     (victim + requester c + growth <=? donor c)
  then Some (Charges (requester c + growth) (donor c - victim) (other c))
  else None.

Theorem one_donor_preserves_limits c growth victim limit repeated cold c' :
  exchange c growth victim limit repeated cold = Some c' ->
  used c' <= used c /\ requester c' <= limit /\
  requester c' <= donor c' /\ other c' = other c /\
  donor c' + victim = donor c /\ requester c' = requester c + growth /\
  repeated = true /\ cold = true.
Proof.
  unfold exchange. destruct (_ && _) eqn:H; [|discriminate].
  repeat rewrite andb_true_iff in H. repeat rewrite Nat.leb_le in H.
  intro E; inversion E; subst. unfold used; simpl. intuition lia.
Qed.

Theorem transferred_credit_stays_funded c growth victim limit repeated cold c' :
  exchange c growth victim limit repeated cold = Some c' ->
  used (Charges (requester c + growth) (donor c - growth) (other c)) = used c /\
  used c' + (victim - growth) = used c.
Proof.
  unfold exchange. destruct (_ && _) eqn:H; [|discriminate].
  repeat rewrite andb_true_iff in H. repeat rewrite Nat.leb_le in H.
  intro E; inversion E; subst. unfold used; simpl. lia.
Qed.

Print Assumptions one_donor_preserves_limits.
Print Assumptions transferred_credit_stays_funded.
