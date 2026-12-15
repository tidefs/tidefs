(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* The provider may retain the descriptors only after each staged piece
   drained exactly. Failure discards the pipe before the status goes out. *)
Definition idle_contents (source : list nat) (written : nat) (ok : bool) :=
  if ok && (written =? length source) then Some (skipn written source) else None.

Theorem retained_pipe_is_empty source written ok bytes :
  idle_contents source written ok = Some bytes -> bytes = [].
Proof.
  unfold idle_contents. destruct (ok && (written =? length source)) eqn:H; try discriminate.
  injection 1 as E. apply andb_true_iff in H as [_ W].
  apply Nat.eqb_eq in W. now rewrite <- E, W, skipn_all.
Qed.

Theorem short_transfer_cannot_retain_pipe source written ok :
  written < length source -> idle_contents source written ok = None.
Proof.
  intro H. unfold idle_contents.
  assert (written =? length source = false) as E by (apply Nat.eqb_neq, Nat.lt_neq; exact H).
  now rewrite E, andb_false_r.
Qed.

Print Assumptions retained_pipe_is_empty.
Print Assumptions short_transfer_cannot_retain_pipe.
