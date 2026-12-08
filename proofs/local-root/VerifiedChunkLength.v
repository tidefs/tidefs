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
End Chunk.
