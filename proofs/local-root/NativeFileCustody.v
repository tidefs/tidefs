(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

(* One admitted lower inode; the checked kernel operations on i_writecount
   are atomic. Zero is Free; positive values count writers; negative values
   count deny-write holders. Only owners may release their own reference.
   Raw media writes and untrusted lower filesystem drivers are out of scope. *)
Inductive count := Free | Writers (additional : nat) | Readers (additional : nat).
Inductive op := OpenWriter | CloseWriter | PinReader | UnpinReader.
Definition step s action :=
  match s,action with
  | Free,OpenWriter => Some (Writers 0)
  | Writers n,OpenWriter => Some (Writers (S n))
  | Writers 0,CloseWriter => Some Free
  | Writers (S n),CloseWriter => Some (Writers n)
  | Free,PinReader => Some (Readers 0)
  | Readers n,PinReader => Some (Readers (S n))
  | Readers 0,UnpinReader => Some Free
  | Readers (S n),UnpinReader => Some (Readers n)
  | _,_ => None
  end.

Theorem writer_excludes_native_pin n : step (Writers n) PinReader = None.
Proof. destruct n; reflexivity. Qed.
Theorem native_pin_excludes_writer n : step (Readers n) OpenWriter = None.
Proof. destruct n; reflexivity. Qed.
Theorem second_pin_survives_first_release n :
  step (Readers (S n)) UnpinReader = Some (Readers n) /\
  step (Readers n) OpenWriter = None.
Proof. destruct n; split; reflexivity. Qed.
Theorem last_pin_release_reopens_writer :
  step (Readers 0) UnpinReader = Some Free /\
  step Free OpenWriter = Some (Writers 0).
Proof. split; reflexivity. Qed.
