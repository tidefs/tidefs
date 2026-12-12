(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

(* Positions are frame slots, on the same held append-only member. The
   verified map must name each successive slot; a hole ends the span. *)
Fixpoint adjacent start positions :=
  match positions with
  | [] => true
  | slot :: rest => (slot =? start) && adjacent (S start) rest
  end.

Definition eligible start positions :=
  (3 <=? length positions) && (length positions <=? 8) && adjacent start positions.

Lemma adjacent_index start positions i slot :
  adjacent start positions = true -> nth_error positions i = Some slot -> slot = start + i.
Proof.
  revert start i. induction positions as [|p ps IH]; intros start [|i] Adj Row; try discriminate.
  - simpl in Adj. apply andb_true_iff in Adj as [Now _]. apply Nat.eqb_eq in Now.
    simpl in Row. injection Row as <-. lia.
  - simpl in Adj. apply andb_true_iff in Adj as [_ Adj]. simpl in Row.
    specialize (IH (S start) i Adj Row). lia.
Qed.

Theorem eligible_span_has_only_named_bounded_slots start positions i slot :
  eligible start positions = true -> nth_error positions i = Some slot ->
  slot = start + i /\ i < 8.
Proof.
  unfold eligible. rewrite !andb_true_iff, !Nat.leb_le. intros [[_ Bound] Adj] Row.
  split; [now apply (adjacent_index start positions)|].
  assert (i < length positions) by (apply nth_error_Some; rewrite Row; discriminate). lia.
Qed.

Section Read.
Context {frame : Type}.
Variable verifies : frame -> bool.
Variable exact_read : option frame.

(* A short/error gather supplies None. A full gather still supplies only a
   candidate frame; on failed verification retry the exact ordinary read. *)
Definition exact_result :=
  match exact_read with Some f => if verifies f then Some f else None | None => None end.
Definition consume span_frame :=
  match span_frame with Some f => if verifies f then Some f else exact_result | None => exact_result end.

Theorem unsuccessful_gather_preserves_exact_result : consume None = exact_result.
Proof. reflexivity. Qed.

Theorem every_returned_frame_is_verified span_frame f :
  consume span_frame = Some f -> verifies f = true.
Proof.
  assert (Exact : exact_result = Some f -> verifies f = true).
  { unfold exact_result. destruct exact_read as [e|]; [|discriminate].
    destruct (verifies e) eqn:E; [intros [= <-]; exact E|discriminate]. }
  destruct span_frame as [s|]; simpl; [|exact Exact].
  destruct (verifies s) eqn:S; [intros [= <-]; exact S|exact Exact].
Qed.
End Read.

Print Assumptions eligible_span_has_only_named_bounded_slots.
Print Assumptions unsuccessful_gather_preserves_exact_result.
Print Assumptions every_returned_frame_is_verified.
