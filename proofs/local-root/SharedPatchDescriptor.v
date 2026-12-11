From Stdlib Require Import List.
Require Import PatchPredecessor MountedWritebackRetry.

(* Offsets and borrowed byte spans are not changed by the existing
   projection. This abstracts allocation/resource failure, not I/O errors,
   which are part of the arbitrary downstream outcome. *)
Section Projection.
Context {Offset Bytes Answer : Type}.
Definition Rows := list (Offset * Bytes).
Definition duplicate (xs : Rows) : Rows :=
  map (fun '(offset, bytes) => (offset, bytes)) xs.

Lemma duplicate_preserves_order_and_values xs : duplicate xs = xs.
Proof. unfold duplicate; induction xs as [|[offset bytes] xs IH]; simpl; [reflexivity | now rewrite IH]. Qed.

Variable run : Rows -> Rows -> Answer.
(* First argument is accounting/range calculation; the second is the
   placement planner and every publication attempt, including retry. *)
Theorem shared_rows_preserve_every_outcome xs :
  run xs (duplicate xs) = run xs xs.
Proof. now rewrite duplicate_preserves_order_and_values. Qed.
End Projection.

Print Assumptions duplicate_preserves_order_and_values.
Print Assumptions shared_rows_preserve_every_outcome.
Print Assumptions one_strict_predecessor_preserves_result.
Print Assumptions rejected_predecessor_cannot_place.
Print Assumptions refused_preparation_retains_the_accepted_owner.
Print Assumptions retry_materializes_the_exact_accepted_version.
