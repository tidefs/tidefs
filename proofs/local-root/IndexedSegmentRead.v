(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* Header decoding and range arithmetic happen before this decision.
   Effects after admission include allocation and a possibly short read. *)
Inductive read_step := RefuseIdentity | RefuseRange | ReadBody (length : nat).

Definition admit_indexed_body exact indexed_len header_len frame_end segment_end :=
  if exact && (indexed_len =? header_len) then
    if frame_end <=? segment_end then ReadBody header_len else RefuseRange
  else RefuseIdentity.

Theorem indexed_body_admission_needs_exact_identity_and_bound
    exact indexed_len header_len frame_end segment_end len :
  admit_indexed_body exact indexed_len header_len frame_end segment_end = ReadBody len ->
  exact = true /\ len = indexed_len /\ frame_end <= segment_end.
Proof.
  unfold admit_indexed_body.
  destruct (exact && (indexed_len =? header_len)) eqn:Bound; [|discriminate].
  destruct (frame_end <=? segment_end) eqn:Fits; [|discriminate].
  apply andb_true_iff in Bound as [Exact Width].
  apply Nat.eqb_eq in Width; apply Nat.leb_le in Fits.
  intros H; inversion H; subst; auto.
Qed.

Print Assumptions indexed_body_admission_needs_exact_identity_and_bound.
