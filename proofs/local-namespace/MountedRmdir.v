(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

Record directory := Directory {
  identity : nat;
  links : nat;
  children : list nat
}.

(* The namespace binding and the retained inode are selected together.
   A descriptor is authority for the old inode, not for its former name. *)
Definition rmdir (selected empty : bool) (handles : nat) old :=
  if selected && empty then
    (None, if handles =? 0 then None else Some (Directory (identity old) 0 nil))
  else (Some (identity old), Some old).

Definition close_detached (remaining : nat) (held : option directory) :=
  if remaining =? 0 then None else held.

Lemma rmdir_retains_exact_open_inode old n :
  rmdir true true (S n) old = (None, Some (Directory (identity old) 0 nil)).
Proof. reflexivity. Qed.

Lemma refused_or_nonempty_rmdir_preserves_namespace selected empty handles old :
  selected = false \/ empty = false ->
  rmdir selected empty handles old = (Some (identity old), Some old).
Proof. intros [-> | ->]; [reflexivity | now destruct selected]. Qed.

Lemma no_handles_retire_detached_inode old n :
  rmdir true true 0 old = (None, None) /\
  close_detached 0 (snd (rmdir true true (S n) old)) = None /\
  close_detached (S n) (snd (rmdir true true (S n) old)) =
    Some (Directory (identity old) 0 nil).
Proof. repeat split. Qed.

Print Assumptions rmdir_retains_exact_open_inode.
Print Assumptions refused_or_nonempty_rmdir_preserves_namespace.
Print Assumptions no_handles_retire_detached_inode.
