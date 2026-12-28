(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.

(* Evidence is a retry hint, never permission to carry over a receipt.
   The same finite cut must still be eligible at the one issuing owner. *)
Definition try_projection live same_cut witnessed changed :=
  live && same_cut && witnessed && changed.
Theorem no_repeat_unchanged l c w : try_projection l c w false = false.
Proof. destruct l,c,w; reflexivity. Qed.
Theorem no_widening l w p : try_projection l false w p = false.
Proof. destruct l; reflexivity. Qed.
Theorem new_evidence_can_resume : try_projection true true true true = true.
Proof. reflexivity. Qed.
Theorem expiry_never_issues c w p : try_projection false c w p = false.
Proof. reflexivity. Qed.
