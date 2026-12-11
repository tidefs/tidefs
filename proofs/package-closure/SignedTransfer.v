(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.

(* Authentication of the manifest and equality of the staged bytes are
   boundary inputs; this model does not prove cryptography or Nix import. *)
Definition may_import (signature revision archive roots closure : bool) :=
  signature && revision && archive && roots && closure.

Theorem import_requires_all : forall s r a p c,
  may_import s r a p c = true ->
  s = true /\ r = true /\ a = true /\ p = true /\ c = true.
Proof. intros [] [] [] [] []; simpl; intuition discriminate. Qed.

Theorem bad_signature_never_imports : forall r a p c,
  may_import false r a p c = false.
Proof. reflexivity. Qed.
