(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* The tree root consumes the last chunk and a frontier of completed
   chunks. Model only dispatch at the one-chunk boundary. Compression,
   exact message byte layout and kernel stack use are outside this model. *)
Section HashDispatch.
Context {chunk cv output digest : Type}.
Variable compress_chunk : chunk -> nat -> output.
Variable fold_left_cv : cv -> output -> output.
Variable root_hash : output -> digest.

Definition finish (frontier : list cv) (last : chunk) (counter : nat) :=
  root_hash (fold_right fold_left_cv (compress_chunk last counter) frontier).

Theorem one_chunk_is_empty_frontier : forall last,
    finish [] last 0 = root_hash (compress_chunk last 0).
Proof. reflexivity. Qed.

Definition byte_chunks (bytes : nat) : nat :=
  if bytes =? 0 then 1 else S ((bytes - 1) / 1024).

Theorem one_chunk_includes_empty_and_full : forall bytes,
    bytes <= 1024 -> byte_chunks bytes = 1.
Proof.
  intros bytes H; unfold byte_chunks.
  destruct (bytes =? 0) eqn:E; [reflexivity|].
  rewrite Nat.div_small; lia.
Qed.

Theorem reserve_frontier_for_multiple_chunks : forall bytes,
    1024 < bytes -> 1 < byte_chunks bytes.
Proof.
  intros bytes H; unfold byte_chunks.
  destruct (bytes =? 0) eqn:E; [apply Nat.eqb_eq in E; lia|].
  assert (Hr : 0 < (bytes - 1) / 1024).
  { apply Nat.div_str_pos; lia. }
  lia.
Qed.
End HashDispatch.
Print Assumptions one_chunk_is_empty_frontier.
Print Assumptions one_chunk_includes_empty_and_full.
Print Assumptions reserve_frontier_for_multiple_chunks.
