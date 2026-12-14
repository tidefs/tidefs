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
  (* A successful bulk codec consumes the input and writes no more than
     capacity bytes. An oversized result is a codec error, not a prefix. *)
  Definition bounded_decode (capacity : nat) (decoded : option (list Byte)) :=
    match decoded with
    | Some bytes => if length bytes <=? capacity then Some bytes else None
    | None => None
    end.

  Definition accept_bulk expected (decoded : option (list Byte)) :=
    match bounded_decode expected decoded with
    | Some bytes => if length bytes =? expected then Some bytes else None
    | None => None
    end.

  Theorem bulk_and_stream_accept_the_same_complete_output expected decoded :
    accept_bulk expected decoded =
      match decoded with
      | Some bytes => if complete_chunk expected bytes then Some bytes else None
      | None => None
      end.
  Proof.
    unfold accept_bulk, bounded_decode.
    destruct decoded as [bytes|]; [|reflexivity].
    destruct (Nat.eq_dec (length bytes) expected) as [Exact | Different].
    - assert (Complete : complete_chunk expected bytes = true).
      { apply (proj2 (exact_output_is_unchanged expected bytes)). exact Exact. }
      rewrite Complete, Exact, Nat.leb_refl. simpl. now rewrite Exact, Nat.eqb_refl.
    - assert (Incomplete : complete_chunk expected bytes = false).
      { destruct (complete_chunk expected bytes) eqn:E; [|reflexivity].
        apply (proj1 (exact_output_is_unchanged expected bytes)) in E. contradiction. }
      apply Nat.eqb_neq in Different. rewrite Incomplete.
      destruct (length bytes <=? expected); simpl; now rewrite ?Different.
  Qed.
End Chunk.
