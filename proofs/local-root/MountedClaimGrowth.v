(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* Costs use the same held reservation on both sides of the comparison.
   Pool-specific shape checks are a separate part of admission. *)
Definition delta next held := next - held.
Definition remaining capacity protected held := capacity - protected - held.

Theorem same_capacity_gate capacity protected held next :
  held < next ->
  (next <= capacity - protected <->
   delta next held <= remaining capacity protected held).
Proof. unfold delta, remaining. lia. Qed.

Theorem scalar_refusal_reports_short_growth capacity protected held next :
  held < next -> capacity - protected < next ->
  remaining capacity protected held < delta next held.
Proof. unfold delta, remaining. lia. Qed.

Theorem claim_consumes_at_most_available capacity protected held :
  remaining capacity protected held <= capacity - protected.
Proof. unfold remaining. lia. Qed.

Theorem root_reserve_gate_uses_same_delta normal checkpoint protected held next :
  held < next ->
  ((next <= normal - protected /\ next <= checkpoint - protected) <->
   (delta next held <= remaining normal protected held /\
    delta next held <= remaining checkpoint protected held)).
Proof. intros H. now rewrite <- !same_capacity_gate by exact H. Qed.

Print Assumptions same_capacity_gate.
Print Assumptions scalar_refusal_reports_short_growth.
Print Assumptions claim_consumes_at_most_available.
Print Assumptions root_reserve_gate_uses_same_delta.
