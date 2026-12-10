From Stdlib Require Import Arith Lia.

Definition clipped (size offset request : nat) := Nat.min (size - offset) request.

Theorem layout_reply_is_inside_eof : forall size offset request,
  offset <= size -> offset + clipped size offset request <= size.
Proof. unfold clipped. intros. pose proof (Nat.le_min_l (size - offset) request). lia. Qed.

Theorem missing_materialized_rows_mean_zero : forall
    (materialized : nat -> Prop) (byte_at : nat -> nat) lo len,
    (forall p, ~ materialized p -> byte_at p = 0) ->
    (forall p, lo <= p < lo + len -> ~ materialized p) ->
    forall p, lo <= p < lo + len -> byte_at p = 0.
Proof. intros. auto. Qed.

Print Assumptions layout_reply_is_inside_eof.
Print Assumptions missing_materialized_rows_mean_zero.
