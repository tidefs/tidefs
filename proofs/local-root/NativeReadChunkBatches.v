(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* Inputs below are full non-final chunks. Each accelerated lane is trusted
   to compute exactly the scalar leaf for its bytes and counter. The final
   chunk retains its Output (not just a CV), including for a full last chunk.
   No statement about compression, machine code, FPU state or member I/O. *)
Section ChunkBatches.
Context {Chunk CV Output Digest : Type}.
Variable leaf : nat -> Chunk -> CV.
Variable absorb : nat -> list CV -> CV -> list CV.
Variable output : nat -> Chunk -> Output.
Variable root : list CV -> Output -> Digest.

Fixpoint numbered {A B} (f : nat -> A -> B) n (items : list A) : list B :=
  match items with
  | [] => []
  | x :: xs => f n x :: numbered f (S n) xs
  end.

Fixpoint reduce n frontier values :=
  match values with
  | [] => frontier
  | v :: vs => reduce (S n) (absorb (S n) frontier v) vs
  end.

Lemma leaves_append n left right :
  numbered leaf n (left ++ right) =
  numbered leaf n left ++ numbered leaf (n + length left) right.
Proof.
  revert n; induction left as [|x xs IH]; intros n; simpl.
  - now rewrite Nat.add_0_r.
  - rewrite IH; replace (n + S (length xs)) with (S n + length xs) by lia.
    reflexivity.
Qed.

Lemma reduction_append n frontier left right :
  reduce n frontier (left ++ right) =
  reduce (n + length left) (reduce n frontier left) right.
Proof.
  revert n frontier; induction left as [|v vs IH]; intros n frontier; simpl.
  - now rewrite Nat.add_0_r.
  - rewrite IH; now replace (n + S (length vs)) with (S n + length vs) by lia.
Qed.

Lemma numbered_length {A B} (f : nat -> A -> B) n xs :
  length (numbered f n xs) = length xs.
Proof. revert n; induction xs; simpl; auto. Qed.

Definition select_batch n chunks (accelerated : option (list CV)) :=
  match accelerated with Some b => b | None => numbered leaf n chunks end.

Theorem same_frontier_after_batch n frontier prefix rest accelerated :
  (forall batch, accelerated = Some batch -> batch = numbered leaf n prefix) ->
  reduce (n + length prefix) (reduce n frontier (select_batch n prefix accelerated))
    (numbered leaf (n + length prefix) rest) =
  reduce n frontier (numbered leaf n (prefix ++ rest)).
Proof.
  intros H.
  destruct accelerated as [batch|]; simpl; [rewrite (H batch eq_refl)|];
    rewrite leaves_append, reduction_append, numbered_length; reflexivity.
Qed.

Theorem same_root_and_final_chunk n frontier prefix rest last accelerated :
  (forall batch, accelerated = Some batch -> batch = numbered leaf n prefix) ->
  root (reduce (n + length prefix) (reduce n frontier (select_batch n prefix accelerated))
    (numbered leaf (n + length prefix) rest))
    (output (n + length prefix + length rest) last) =
  root (reduce n frontier (numbered leaf n (prefix ++ rest)))
    (output (n + length (prefix ++ rest)) last).
Proof.
  intros H; rewrite same_frontier_after_batch by exact H.
  rewrite length_app, Nat.add_assoc; reflexivity.
Qed.

Theorem batch_does_not_consume_last groups chunks :
  groups * 8 <= chunks - 1 -> chunks > 0 -> groups * 8 < chunks.
Proof. lia. Qed.
End ChunkBatches.

Print Assumptions same_frontier_after_batch.
Print Assumptions same_root_and_final_chunk.
Print Assumptions batch_does_not_consume_last.
