From Stdlib Require Import Arith Bool Lia.

Definition hosted_length (size offset request : nat) := Nat.min (size - offset) request.
Definition admits_length (limit width : nat) := (0 <? width) && (width <=? limit).

Theorem admitted_range_is_inside_file : forall limit size offset request,
  admits_length limit (hosted_length size offset request) = true ->
  offset < size /\ offset + hosted_length size offset request <= size /\
  hosted_length size offset request <= request.
Proof.
  intros limit size offset request H. unfold admits_length in H.
  apply andb_true_iff in H as [H _]. apply Nat.ltb_lt in H.
  unfold hosted_length in *. pose proof (Nat.le_min_l (size - offset) request).
  pose proof (Nat.le_min_r (size - offset) request). lia.
Qed.

Theorem a_positive_tail_is_not_refused : forall limit size offset request,
  offset < size -> 0 < request -> request <= limit ->
  admits_length limit (hosted_length size offset request) = true.
Proof.
  intros. apply andb_true_iff. split.
  - apply Nat.ltb_lt. unfold hosted_length. lia.
  - apply Nat.leb_le. unfold hosted_length. lia.
Qed.

Print Assumptions admitted_range_is_inside_file.
Print Assumptions a_positive_tail_is_not_refused.
