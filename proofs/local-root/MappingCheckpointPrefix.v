(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* Inputs describe the exact checked append and the existing selector.
   No relationship between a device flush and these facts is assumed. *)
Definition seal (readback : bool) (planned seen : nat) : bool :=
  readback && Nat.eqb planned seen.
Definition open_successor (verified selected : bool) := verified && selected.

Theorem visible_prefix_was_checked readback planned seen selected :
  open_successor (seal readback planned seen) selected = true ->
  readback = true /\ planned = seen /\ selected = true.
Proof.
  unfold open_successor, seal.
  intros H. apply andb_true_iff in H as [S C].
  apply andb_true_iff in S as [R B].
  apply Nat.eqb_eq in B. auto.
Qed.

Theorem seal_does_not_select readback planned seen :
  open_successor (seal readback planned seen) false = false.
Proof. unfold open_successor. apply andb_false_r. Qed.
