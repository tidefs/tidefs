(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive placement := GroupPrefix | SingleInstall.
Definition admits (_ : placement) (unreaped exact fresh buffered funded : bool) :=
  unreaped && exact && fresh && buffered && funded.

Theorem no_admission_after_reap p e f b k : admits p false e f b k = false.
Proof. reflexivity. Qed.

Theorem no_admission_to_an_old_inode p u e b k : admits p u e false b k = false.
Proof. destruct u, e; reflexivity. Qed.

Theorem no_publication_authority p u e f k : admits p u e f false k = false.
Proof. destruct u, e, f; reflexivity. Qed.

Theorem eligible_body_does_not_depend_on_placement p :
  admits p true true true true true = true.
Proof. reflexivity. Qed.
