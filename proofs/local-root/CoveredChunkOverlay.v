(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Offsets are mathematical naturals; the implementation checks the slice
   bounds and falls back when it cannot supply the entire chunk. Decoding
   the predecessor layout and sealing placement are outside this model. *)
Section Overlay.
  Context {Byte : Type}.
  Variable old replacement : nat -> Byte.
  Variables chunk_start chunk_len patch_start patch_len : nat.

  Definition overlay (absolute : nat) : Byte :=
    if (patch_start <=? absolute) && (absolute <? patch_start + patch_len)
    then replacement (absolute - patch_start) else old absolute.

  Theorem covered_chunk_is_exact_replacement i :
    patch_start <= chunk_start ->
    chunk_start + chunk_len <= patch_start + patch_len ->
    i < chunk_len ->
    chunk_start + i - patch_start < patch_len /\
    overlay (chunk_start + i) = replacement (chunk_start - patch_start + i).
  Proof.
    intros before after within. split; [lia |].
    unfold overlay.
    assert (L : (patch_start <=? chunk_start + i) = true) by (apply Nat.leb_le; lia).
    assert (R : (chunk_start + i <? patch_start + patch_len) = true) by (apply Nat.ltb_lt; lia).
    rewrite L, R. simpl. now replace (chunk_start + i - patch_start) with (chunk_start - patch_start + i) by lia.
  Qed.
End Overlay.
