(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.

Inductive turn := Idle | FileBody | FileRoot | Other.
Definition buffered_allowed (held : turn) (private_window : bool) :=
  match held with Idle => true | FileBody | FileRoot => private_window | Other => false end.
Definition full_allowed (held : turn) := match held with Idle => true | _ => false end.
Definition both_prepared (first mate qualified : bool) := first && mate && qualified.

Theorem group_never_lends_full_stage p : buffered_allowed FileBody p = p /\ full_allowed FileBody = false.
Proof. split; reflexivity. Qed.

Theorem failed_mate_preflight_lends_neither first qualified : both_prepared first false qualified = false.
Proof. destruct first; reflexivity. Qed.

Theorem mirror_requires_exact_qualification first mate : both_prepared first mate false = false.
Proof. destruct first, mate; reflexivity. Qed.

Print Assumptions group_never_lends_full_stage.
Print Assumptions failed_mate_preflight_lends_neither.
Print Assumptions mirror_requires_exact_qualification.
