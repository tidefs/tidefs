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

(* Open reads the live directory table by ID, not the namespace binding.
   A non-directory or retired inode has no entry in this projection. *)
Definition reopen_directory (live : nat -> option directory) inode :=
  option_map identity (live inode).

Lemma reopen_after_name_reuse old replacement live :
  identity old <> identity replacement ->
  live (identity old) = Some (Directory (identity old) 0 nil) ->
  live (identity replacement) = Some replacement ->
  reopen_directory live (identity old) = Some (identity old).
Proof. intros _ Held _. unfold reopen_directory. now rewrite Held. Qed.

Lemma reopen_retired_directory_refuses live inode :
  live inode = None -> reopen_directory live inode = None.
Proof. intro Retired. unfold reopen_directory. now rewrite Retired. Qed.

Print Assumptions reopen_after_name_reuse.
Print Assumptions reopen_retired_directory_refuses.
