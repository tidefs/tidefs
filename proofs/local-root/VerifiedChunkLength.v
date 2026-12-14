(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Section Chunk.
  Context {Byte : Type}.

  (* The probe represents reading one byte past the fixed output buffer,
     provided the codec ultimately reports clean EOF. *)
  Definition complete_chunk (expected : nat) (produced : list Byte) :=
    Nat.eqb (length (firstn (S expected) produced)) expected.

  Theorem exact_output_is_unchanged expected (produced : list Byte) :
    complete_chunk expected produced = true <-> length produced = expected.
  Proof.
    unfold complete_chunk. rewrite Nat.eqb_eq, length_firstn.
    destruct (Nat.le_ge_cases (S expected) (length produced)) as [larger | fits].
    - rewrite Nat.min_l by exact larger. lia.
    - rewrite Nat.min_r by exact fits. reflexivity.
  Qed.
  (* Receipt validators must bound the reference before allocating an output
     buffer. An inspection caller can supply a row not yet checked for geometry. *)
  Definition admit_receipt_output (ceiling requested : nat) :=
    (0 <? requested) && (requested <=? ceiling).

  Theorem admitted_receipt_output_is_positive_and_bounded ceiling requested :
    admit_receipt_output ceiling requested = true <-> 0 < requested <= ceiling.
  Proof. unfold admit_receipt_output. now rewrite andb_true_iff, Nat.ltb_lt, Nat.leb_le. Qed.

  Inductive decision := Accept | Refuse | Continue.

  Definition check_step frame_end input_size output_size old_in old_out used_in used_out :=
    if frame_end && (used_in =? input_size) then
      if used_out =? output_size then Accept else Refuse
    else if (old_in =? used_in) && (old_out =? used_out) then Refuse else Continue.

  Theorem stable_stream_accepts_only_at_the_exact_end ended si so i0 o0 i o :
    check_step ended si so i0 o0 i o = Accept <->
    ended = true /\ i = si /\ o = so.
  Proof.
    unfold check_step.
    destruct (ended && (i =? si)) eqn:End;
      destruct (o =? so) eqn:Length;
      try destruct ((i0 =? i) && (o0 =? o));
      rewrite ?andb_true_iff, ?andb_false_iff, ?Nat.eqb_eq, ?Nat.eqb_neq in *;
      intuition congruence.
  Qed.

  Theorem a_continuing_step_advances_a_cursor ended si so i0 o0 i o :
    i0 <= i -> o0 <= o ->
    check_step ended si so i0 o0 i o = Continue -> i0 + o0 < i + o.
  Proof.
    unfold check_step.
    destruct (ended && (i =? si)); [destruct (o =? so); discriminate|].
    destruct ((i0 =? i) && (o0 =? o)) eqn:E; [discriminate|].
    apply andb_false_iff in E. destruct E as [E | E]; apply Nat.eqb_neq in E; lia.
  Qed.
End Chunk.
