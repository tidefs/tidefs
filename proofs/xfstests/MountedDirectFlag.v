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

(* A present READ flag can be zero. Unlike an absent flag, zero must
   override O_DIRECT on a readable local descriptor. *)
Definition read_needs_alignment (saved : bool) (current : option bool) :=
  match current with Some flag => flag | None => saved end.

Lemma read_current_flag_overrides_saved saved flag :
  read_needs_alignment saved (Some flag) = flag.
Proof. reflexivity. Qed.

Lemma read_without_current_flag_uses_saved saved :
  read_needs_alignment saved None = saved.
Proof. reflexivity. Qed.

Print Assumptions clearing_current_direct_disables_alignment.
Print Assumptions setting_current_direct_requires_alignment.
Print Assumptions page_writeback_ignores_direct_flags.
Print Assumptions read_current_flag_overrides_saved.
Print Assumptions read_without_current_flag_uses_saved.
