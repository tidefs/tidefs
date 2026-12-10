From Stdlib Require Import Arith Lia.

Theorem indexed_read_envelope : forall base cap overhead indexed known_tail actual actual_tail,
  base + overhead + indexed + known_tail <= cap ->
  actual = indexed -> actual_tail <= known_tail ->
  base + overhead + actual + actual_tail <= cap.
Proof. intros. lia. Qed.

Theorem charge_actual_bounded_by_reserved : forall budget used indexed known_tail actual actual_tail,
  used + indexed + known_tail <= budget ->
  actual = indexed -> actual_tail <= known_tail ->
  used + actual + actual_tail <= budget.
Proof. intros. lia. Qed.

Print Assumptions indexed_read_envelope.
Print Assumptions charge_actual_bounded_by_reserved.
