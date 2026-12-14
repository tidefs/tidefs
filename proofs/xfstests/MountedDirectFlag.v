(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Definition needs_alignment (page_write saved reported : bool) (current : option bool) :=
  negb page_write &&
    match current with Some flag => flag | None => saved || reported end.

Lemma clearing_current_direct_disables_alignment reported :
  needs_alignment false true reported (Some false) = false.
Proof. reflexivity. Qed.

Lemma setting_current_direct_requires_alignment saved reported :
  needs_alignment false saved reported (Some true) = true.
Proof. reflexivity. Qed.

Lemma page_writeback_ignores_direct_flags saved reported current :
  needs_alignment true saved reported current = false.
Proof. reflexivity. Qed.

Print Assumptions clearing_current_direct_disables_alignment.
Print Assumptions setting_current_direct_requires_alignment.
Print Assumptions page_writeback_ignores_direct_flags.
